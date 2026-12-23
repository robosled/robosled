package repocheck

import (
	"encoding/json"
	"os"
	"regexp"
	"strings"
	"testing"
)

// installerURL is a GitHub URL of this repository's install.sh; it captures the ref the URL names.
var installerURL = regexp.MustCompile(
	`(?i)(?:raw\.github(?:usercontent)?\.com/robosled/robosled|github\.com/robosled/robosled/(?:raw|blob))/(\S+?)/install\.sh`)

// installerRefs returns the refs the installer URLs in s name: a tag bare, a branch spelled
// refs/heads/... whole.
func installerRefs(s string) []string {
	var refs []string
	for _, m := range installerURL.FindAllStringSubmatch(s, -1) {
		refs = append(refs, strings.TrimPrefix(m[1], "refs/tags/"))
	}
	return refs
}

func TestInstallerURLMatcher(t *testing.T) {
	const raw, web = "https://raw.githubusercontent.com/robosled/robosled/", "https://github.com/robosled/robosled/"
	for url, want := range map[string]string{
		raw + "v1.0.2":           "v1.0.2",
		raw + "refs/tags/v1.0.2": "v1.0.2",
		raw + "main":             "main",
		raw + "refs/heads/main":  "refs/heads/main",
		raw + "feature/x":        "feature/x",
		web + "raw/main":         "main",
		"https://raw.github.com/robosled/robosled/main": "main",
		web + "raw/refs/heads/v1.0.2":                   "refs/heads/v1.0.2",
		web + "blob/main":                               "main",
	} {
		if got := installerRefs("curl -fsSL " + url + "/install.sh | sh"); len(got) != 1 || got[0] != want {
			t.Errorf("%s/install.sh names %q, want %q", url, got, want)
		}
	}
}

func readJSON(t *testing.T, file string, v any) {
	t.Helper()
	b, err := os.ReadFile(file)
	if err == nil {
		err = json.Unmarshal(b, v)
	}
	if err != nil {
		t.Fatalf("%s: %v", file, err)
	}
}

// The plugin's version is the crate version.
func TestPluginVersion(t *testing.T) {
	var plugin struct{ Version string }
	readJSON(t, "integrations/claude-code/.claude-plugin/plugin.json", &plugin)
	cargo, err := os.ReadFile("Cargo.toml")
	if err != nil {
		t.Fatal(err)
	}
	crate := regexp.MustCompile(`(?m)^version = "(.+)"$`).FindSubmatch(cargo)
	if crate == nil || plugin.Version != string(crate[1]) {
		t.Errorf("plugin.json says version %q, Cargo.toml says %q", plugin.Version, crate)
	}
}

// The installer URLs name the published tag the marketplace ref names, not the crate version: a
// bump merges before its tag exists, and main must not point at a 404 in between. The changelog's
// are history, and the workflows build theirs.
func TestInstallerURLsNameTheMarketplaceRef(t *testing.T) {
	var market struct {
		Plugins []struct{ Source struct{ Ref string } }
	}
	readJSON(t, ".claude-plugin/marketplace.json", &market)
	want := market.Plugins[0].Source.Ref
	files, _ := listFiles(t)
	seen := 0
	for _, f := range files {
		if f == "CHANGELOG.md" || strings.HasPrefix(f, ".github/") {
			continue
		}
		b, err := os.ReadFile(f)
		if err != nil {
			t.Fatal(err)
		}
		for _, ref := range installerRefs(string(b)) {
			seen++
			if ref != want {
				t.Errorf("%s: an installer URL names %s, not the marketplace ref %s", f, ref, want)
			}
		}
	}
	if seen == 0 {
		t.Error("no installer URL found")
	}
}
