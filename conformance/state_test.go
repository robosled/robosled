//go:build robosled_testhooks && unix

package conformance

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"

	"golang.org/x/sys/unix"

	"github.com/robosled/robosled/internal/wire"
)

// The suite's own reader and writer of a state directory. It shares no code with the binary
// under test and follows PROTOCOL.md, not an implementation: the traces check what the binary
// did through it, so a defect of the binary's reading cannot hide behind the same defect here.
// It covers what the traces read, nothing more: it never orders the queue by an override (no
// trace moves a ticket) and never reads the configuration. It is stricter than section 7.2 in one
// place: a live hold whose body never decodes, or disagrees with its name, is an error here, where a
// client counts it at the cold start need. A trace about such a hold reads the directory itself.

// The layout (PROTOCOL.md section 4.4) and the test hooks' files.
const (
	FormatFile   = "FORMAT"
	AdmitLock    = "admit.lock"
	GenFile      = "gen"
	QueueDir     = "queue"
	HoldsDir     = "holds"
	CancelDir    = "cancel"
	QuietDir     = "quiet"
	DegradedFile = "degraded"
	WatchFile    = "watch.json"
	LogDir       = "log"
	RunLog       = "runs.jsonl"
	RunLogOld    = "runs.1.jsonl"
	ConfigFile   = "config.toml"
	TelemetryDir = "telemetry"
	EventsFile   = "events.jsonl"

	readingsFile = "readings"        // the machine readings hook's file in the hook directory
	offsetFile   = "realtime-offset" // the wall-clock offset hook's file in the hook directory
)

const (
	ourFormat  = 8                // the format the binary implements (section 7.6)
	maxEntries = 65536            // the most entries a directory of the layout holds (section 4.4)
	maxBody    = 8192             // the largest body of a ticket, hold or cancel request (section 7.2)
	measuredNS = 6 * time.Second  // a hold's sample this young is its run measuring it (section 12.1)
	periodNS   = 2 * time.Second  // the watchdog's tick period (section 23.1)
	stallAfter = 10 * time.Second // an unchanged ticket is STALLED after this (section 10.2)
)

// Report is what the reader found in the state directory. It is read outside the section, so it
// can be momentarily inconsistent.
type Report struct {
	Format      int    // 0 when FORMAT is absent or malformed
	FormatError string // set when FORMAT is malformed
	Gen         int64
	Tickets     []TicketInfo // in name order, which is queue order without overrides
	Holds       []HolderInfo // live holds, in name order
	DeadHolds   []string     // holds whose probe took the lock, awaiting reconciliation
	Cancels     []string     // pending cancel requests, by ticket id
	Ignored     map[string]int
	Section     SectionInfo
	Degraded    *DegradedInfo // nil when degraded mode is not recorded
	Mem         struct{ ReservedMiB int64 }
}

// TicketInfo is one ticket of queue/.
type TicketInfo struct {
	Name, ID, Label string
	PID             int
	NeedMiB         int64
	CreatedNS       int64 // the run's arrival
	MtimeNS         int64 // the last refresh
	Dead            bool  // its probe took the lock: nobody holds its descriptor
}

// HolderInfo is one live hold of holds/.
type HolderInfo struct {
	Name, ID, Label string
	PID             int
	StartNS         int64
	NeedMiB         int64 // what the hold reserves now (section 12.1)
	FootprintMiB    int64
	Quiet           bool // a quiet mark names it (section 7.18)
}

// SectionInfo is whether some client is inside the admission section, and the pid admit.lock's
// informational body names (0 when it names none).
type SectionInfo struct {
	Held bool
	PID  int
}

// DegradedInfo is the degraded-mode record; a malformed one reads as an empty record.
type DegradedInfo struct {
	Reason string
	Count  int64
}

// readState reads the state directory dir. A directory that does not exist reads as empty.
func readState(dir string) (Report, error) {
	r := Report{Ignored: map[string]int{}}
	switch line, err := os.ReadFile(filepath.Join(dir, FormatFile)); {
	case errors.Is(err, fs.ErrNotExist):
	case err != nil:
		return r, err
	default:
		n, ok := formatLine(line)
		if !ok {
			r.FormatError = fmt.Sprintf("malformed FORMAT %q", line)
		}
		r.Format = n
	}
	if body, err := os.ReadFile(filepath.Join(dir, GenFile)); err == nil {
		g, _ := wire.DecodeGen(body) // a malformed gen reads as 0
		r.Gen = g.Gen
	}

	names, err := listEntries(dir, QueueDir, wire.ParseName, &r)
	if err != nil {
		return r, err
	}
	for _, name := range names {
		body, mtime, dead, err := readEntry(filepath.Join(dir, QueueDir, name))
		if errors.Is(err, fs.ErrNotExist) {
			continue
		}
		if err != nil {
			return r, err
		}
		tk, err := wire.DecodeTicket(body)
		if err != nil {
			r.Ignored[QueueDir]++
			continue
		}
		id, _ := wire.ParseName(name)
		r.Tickets = append(r.Tickets, TicketInfo{Name: name, ID: id.String(), Label: tk.Label, PID: id.PID,
			NeedMiB: tk.NeedMiB, CreatedNS: tk.CreatedNS, MtimeNS: mtime, Dead: dead})
	}

	if names, err = listEntries(dir, HoldsDir, wire.ParseName, &r); err != nil {
		return r, err
	}
	for _, name := range names {
		h, dead, err := readHold(filepath.Join(dir, HoldsDir, name))
		switch {
		case errors.Is(err, fs.ErrNotExist):
			continue
		case err != nil:
			return r, err
		case dead:
			r.DeadHolds = append(r.DeadHolds, name)
			continue
		}
		id, _ := wire.ParseName(name)
		if h.PID != id.PID || uint64(h.StartNS) != id.OrderKey {
			return r, fmt.Errorf("live hold %s: its body names pid %d and start %d", name, h.PID, h.StartNS)
		}
		_, err = os.Lstat(filepath.Join(dir, QuietDir, id.String()))
		info := HolderInfo{Name: name, ID: id.String(), Label: h.Label, PID: h.PID, StartNS: h.StartNS,
			NeedMiB: reserves(h, time.Now().UnixNano()), FootprintMiB: h.FootprintMiB, Quiet: err == nil}
		r.Holds = append(r.Holds, info)
		r.Mem.ReservedMiB += info.NeedMiB
	}

	if r.Cancels, err = listEntries(dir, CancelDir, wire.ParseID, &r); err != nil {
		return r, err
	}
	if r.Section, err = section(dir); err != nil {
		return r, err
	}
	switch body, err := os.ReadFile(filepath.Join(dir, DegradedFile)); {
	case errors.Is(err, fs.ErrNotExist):
	case err != nil:
		return r, err
	default:
		d, _ := wire.DecodeDegraded(body) // degraded mode is recorded whatever the body
		r.Degraded = &DegradedInfo{Reason: d.Reason, Count: d.Count}
	}
	return r, nil
}

// formatLine parses FORMAT's line, `robosled-protocol <n>` with an optional final LF.
func formatLine(line []byte) (int, bool) {
	digits, ok := bytes.CutPrefix(bytes.TrimSuffix(line, []byte("\n")), []byte("robosled-protocol "))
	if !ok || len(digits) == 0 || len(digits) > 9 || bytes.ContainsFunc(digits, func(r rune) bool { return r < '0' || r > '9' }) {
		return 0, false
	}
	n, _ := strconv.Atoi(string(digits))
	return n, true
}

// listEntries lists the directory sub of dir in name order: the names its grammar parse accepts,
// of regular files of this user that no group or other may write (section 4.2). Every other name
// but a temporary file's is counted in r.Ignored. A directory that does not exist is empty.
func listEntries(dir, sub string, parse func(string) (wire.ID, bool), r *Report) ([]string, error) {
	ents, err := os.ReadDir(filepath.Join(dir, sub))
	if errors.Is(err, fs.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	if len(ents) > maxEntries {
		return nil, fmt.Errorf("%s holds %d entries, more than %d", sub, len(ents), maxEntries)
	}
	var names []string
	for _, ent := range ents {
		name := ent.Name()
		if strings.HasPrefix(name, ".tmp-") {
			continue
		}
		fi, err := ent.Info()
		if errors.Is(err, fs.ErrNotExist) {
			continue
		}
		if err != nil {
			return nil, err
		}
		st, _ := fi.Sys().(*syscall.Stat_t)
		if _, ok := parse(name); !ok || !fi.Mode().IsRegular() || st == nil || int(st.Uid) != os.Getuid() ||
			fi.Mode().Perm()&0o022 != 0 {
			r.Ignored[sub]++
			continue
		}
		names = append(names, name)
	}
	return names, nil
}

// readEntry reads the body and mtime of a ticket or hold and probes its lock: dead is true when
// the probe took it, so that no other description holds it (section 6). The probe's lock is
// released at once.
func readEntry(path string) (body []byte, mtimeNS int64, dead bool, err error) {
	fd, err := unix.Open(path, unix.O_RDONLY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		return nil, 0, false, &fs.PathError{Op: "open", Path: path, Err: err}
	}
	f := os.NewFile(uintptr(fd), path)
	defer f.Close()
	if body, err = io.ReadAll(io.LimitReader(f, maxBody+1)); err != nil {
		return nil, 0, false, err
	}
	fi, err := f.Stat()
	if err != nil {
		return nil, 0, false, err
	}
	switch err := unix.Flock(fd, unix.LOCK_EX|unix.LOCK_NB); {
	case err == nil:
		dead = true
	case !errors.Is(err, unix.EWOULDBLOCK):
		return nil, 0, false, err
	}
	return body, fi.ModTime().UnixNano(), dead, nil
}

// readHold reads and probes a hold. Its holder rewrites a live hold's body in place, so a read
// can be torn: a body that does not decode is read again, and only one that never decodes in
// a second is an error.
func readHold(path string) (h wire.Hold, dead bool, err error) {
	for range 50 {
		var body []byte
		if body, _, dead, err = readEntry(path); err != nil || dead {
			return h, dead, err
		}
		if h, err = wire.DecodeHold(body); err == nil {
			return h, false, nil
		}
		time.Sleep(pollStep)
	}
	return h, false, fmt.Errorf("live hold %s: %w", path, err)
}

// reserves is what a live hold reserves at nowNS (section 12.1): its need_mib while its run
// measures it, and the larger of need_mib and asked_mib otherwise.
func reserves(h wire.Hold, nowNS int64) int64 {
	age := nowNS - h.SampledNS
	if !h.ChildExited && h.SampledNS > 0 && age >= 0 && age <= int64(measuredNS) {
		return h.NeedMiB
	}
	return max(h.NeedMiB, h.AskedMiB)
}

// section probes admit.lock without creating it and reads the pid of its informational body
// (section 7.7). The probe's momentary lock can make another client's single attempt to enter
// find the section busy for that instant.
func section(dir string) (SectionInfo, error) {
	var s SectionInfo
	body, _, free, err := readEntry(filepath.Join(dir, AdmitLock))
	if errors.Is(err, fs.ErrNotExist) {
		return s, nil
	}
	if err != nil {
		return s, err
	}
	s.Held = !free
	if a, err := wire.DecodeAdmitLock(body); err == nil {
		s.PID = a.PID
	}
	return s, nil
}

// ---------------------------------------------------------------- writing

// enterSection enters the admission section of dir as a client does (section 8): it takes
// admit.lock, creating it when needed, retrying until ctx ends, and writes FORMAT when it is
// absent. The caller leaves by closing the returned file.
func enterSection(ctx context.Context, dir string) (*os.File, error) {
	f, err := os.OpenFile(filepath.Join(dir, AdmitLock), os.O_RDWR|os.O_CREATE|syscall.O_NOFOLLOW, 0o600)
	if err != nil {
		return nil, err
	}
	for {
		err := unix.Flock(int(f.Fd()), unix.LOCK_EX|unix.LOCK_NB)
		if err == nil {
			break
		}
		if !errors.Is(err, unix.EWOULDBLOCK) {
			f.Close()
			return nil, err
		}
		select {
		case <-ctx.Done():
			f.Close()
			return nil, ctx.Err()
		case <-time.After(10 * time.Millisecond):
		}
	}
	if _, err := os.Stat(filepath.Join(dir, FormatFile)); errors.Is(err, fs.ErrNotExist) {
		err = replaceFile(dir, FormatFile, fmt.Appendf(nil, "robosled-protocol %d\n", ourFormat))
		if err != nil {
			f.Close()
			return nil, err
		}
	}
	return f, nil
}

// replaceFile replaces dir/name with body through a temporary file and a rename (section 11).
func replaceFile(dir, name string, body []byte) error {
	tmp := filepath.Join(dir, fmt.Sprintf(".tmp-%010d-%06d", os.Getpid(), nextSeq()))
	if err := os.WriteFile(tmp, body, 0o600); err != nil {
		return err
	}
	return os.Rename(tmp, filepath.Join(dir, name))
}

// writeHold publishes a hold started at startNS, labelled label, with body as given, inside the
// section (section 11): a temporary file, locked and written, renamed to its name. The hold stays
// live until the returned file is closed.
func writeHold(dir string, startNS int64, label string, body []byte) (*os.File, error) {
	seq := nextSeq()
	holds := filepath.Join(dir, HoldsDir)
	if err := os.MkdirAll(holds, 0o700); err != nil {
		return nil, err
	}
	tmp := filepath.Join(holds, fmt.Sprintf(".tmp-%010d-%06d", os.Getpid(), seq))
	f, err := os.OpenFile(tmp, os.O_RDWR|os.O_CREATE|os.O_EXCL|syscall.O_NOFOLLOW, 0o600)
	if err != nil {
		return nil, err
	}
	if err := unix.Flock(int(f.Fd()), unix.LOCK_EX|unix.LOCK_NB); err != nil {
		f.Close()
		return nil, err
	}
	if _, err := f.Write(body); err != nil {
		f.Close()
		return nil, err
	}
	if err := os.Rename(tmp, filepath.Join(holds, wire.HoldName(startNS, os.Getpid(), seq, label))); err != nil {
		f.Close()
		return nil, err
	}
	return f, nil
}

// bumpGen increases gen by one inside the section (section 7.8).
func bumpGen(dir string) error {
	var g wire.Gen
	if body, err := os.ReadFile(filepath.Join(dir, GenFile)); err == nil {
		g, _ = wire.DecodeGen(body)
	}
	g.Gen++
	body, err := wire.EncodeGen(g)
	if err != nil {
		return err
	}
	return replaceFile(dir, GenFile, body)
}

var seqs struct {
	sync.Mutex
	n int
}

// nextSeq is this process's next name sequence number.
func nextSeq() int {
	seqs.Lock()
	defer seqs.Unlock()
	seqs.n = wire.NextSeq(seqs.n)
	return seqs.n
}

// ---------------------------------------------------------------- run log and watch.json

// RunRecord is one run-log line (PROTOCOL.md section 20), the keys the traces write or read.
type RunRecord struct {
	TimeNS     int64    `json:"time_ns"`
	Label      string   `json:"label"`
	WaitedS    float64  `json:"waited_s"`
	RanS       float64  `json:"ran_s"`
	UserS      *float64 `json:"user_s,omitempty"`
	SysS       *float64 `json:"sys_s,omitempty"`
	TickShare  *float64 `json:"tick_share,omitempty"`
	MemPeakKiB *int64   `json:"mem_peak_kib,omitempty"`
	MemWindowS *float64 `json:"mem_window_s,omitempty"`
	Stops      int      `json:"stops,omitempty"`
	Exit       int      `json:"exit"`
	FailOpen   string   `json:"fail_open"`
}

// AppendRuns appends each record as one line of the run log, as a run does.
func (e Env) AppendRuns(recs ...RunRecord) {
	e.t.Helper()
	dir := filepath.Join(e.Dir, LogDir)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		e.t.Fatal(err)
	}
	f, err := os.OpenFile(filepath.Join(dir, RunLog), os.O_WRONLY|os.O_CREATE|os.O_APPEND, 0o600)
	if err != nil {
		e.t.Fatal(err)
	}
	defer f.Close()
	for _, rec := range recs {
		line, err := json.Marshal(rec)
		if err == nil {
			_, err = f.Write(append(line, '\n'))
		}
		if err != nil {
			e.t.Fatal(err)
		}
	}
}

// Runs reads the run log, the rotated generation first, skipping lines it cannot parse.
func (e Env) Runs() []RunRecord {
	e.t.Helper()
	var runs []RunRecord
	for _, name := range []string{RunLogOld, RunLog} {
		data, err := os.ReadFile(filepath.Join(e.Dir, LogDir, name))
		if errors.Is(err, fs.ErrNotExist) {
			continue
		}
		if err != nil {
			e.t.Fatal(err)
		}
		for line := range bytes.Lines(data) {
			var r RunRecord
			if json.Unmarshal(line, &r) == nil {
				runs = append(runs, r)
			}
		}
	}
	return runs
}

// The watchdog's levels (PROTOCOL.md section 23.4).
const (
	levelGreen  = 0
	levelYellow = 2
	levelFloor  = 4
)

// watchState is watch.json (PROTOCOL.md section 7.11), the keys the traces read.
type watchState struct {
	SampledNS int64 `json:"sampled_ns"`
	Sample    struct {
		Host struct {
			WallNS int64 `json:"wall_ns"`
		} `json:"host"`
		Jobs []job `json:"jobs"`
	} `json:"sample"`
	Detector Detector `json:"detector"`
}

// job is a running hold in a sample, as a stop round chooses from them.
type job struct {
	Hold         string `json:"hold"`
	FootprintMiB int64  `json:"footprint_mib"`
}

// Detector is watch.json's detector, the keys the traces read.
type Detector struct {
	Level       int               `json:"level"`
	LastRoundNS int64             `json:"last_round_ns"`
	Stop        []string          `json:"stop"`
	Window      []json.RawMessage `json:"window"`
	Gate        bool              `json:"gate"`
}

// readWatch reads watch.json; a missing or malformed one is the empty state.
func (e Env) readWatch() watchState {
	e.t.Helper()
	var w watchState
	body, err := os.ReadFile(filepath.Join(e.Dir, WatchFile))
	if err != nil && !errors.Is(err, fs.ErrNotExist) {
		e.t.Fatal(err)
	}
	if json.Unmarshal(body, &w) != nil {
		w = watchState{}
	}
	return w
}
