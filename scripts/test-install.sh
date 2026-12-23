#!/bin/sh
# Tests install.sh against a fake release on disk, with no network: shims for uname, curl and gh on a
# PATH that holds only the tools install.sh uses. The curl shim answers the latest-release redirect
# and https://api.github.com/meta itself and passes file:// URLs to the real curl; the gh shim logs
# its arguments and verifies an attestation only for the identity install.sh must ask for.
#
#   sh scripts/test-install.sh [test name...]
#
# INSTALL_SH names the script under test (default: install.sh beside this directory).
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
install_sh=${INSTALL_SH:-$root/install.sh}
work=$(mktemp -d "${TMPDIR:-/tmp}/test-install.XXXXXX")
work=$(cd "$work" && pwd -P) # the path install.sh prints, with no // or symlink in it
trap 'rm -rf "$work"' EXIT

tag=v9.9.9
real_curl=$(command -v curl)

# The tools install.sh uses, and nothing else: gh is on PATH only where a test puts its shim.
tools=$work/tools
mkdir -p "$tools"
for t in sh cat awk cut mkdir cp chmod mv rm mktemp tar gzip sha256sum shasum; do
	p=$(command -v "$t") && ln -s "$p" "$tools/$t"
done

# The fake release: a stub binary in linux_amd64's and darwin_arm64's archives and their
# checksums.txt, under $tag and under two tags install.sh must refuse, with matching checksums.
release=$work/release
mkdir -p "$work/stage"
# shellcheck disable=SC2016 # the stub's own script
printf '#!/bin/sh\n[ "${1-}" != hold ] || sleep 10\necho "robosled stub"\n' >"$work/stage/robosled"
chmod 755 "$work/stage/robosled"
for r in "$tag" x1.0.0 nightly; do
	mkdir -p "$release/download/$r"
	(
		cd "$release/download/$r"
		for system in linux_amd64 darwin_arm64; do
			tar -czf "robosled_${r#v}_$system.tar.gz" -C "$work/stage" robosled
		done
		if command -v sha256sum >/dev/null 2>&1; then sha256sum -- *.gz; else shasum -a 256 -- *.gz; fi >checksums.txt
	)
done

shims=$work/shims
mkdir -p "$shims"
cat >"$shims/uname" <<'EOF'
#!/bin/sh
case $1 in -s) echo "${FAKE_UNAME_S:-Linux}" ;; -m) echo "${FAKE_UNAME_M:-x86_64}" ;; *) exit 2 ;; esac
EOF
cat >"$shims/sysctl" <<'EOF'
#!/bin/sh
[ "$*" = "-n hw.optional.arm64" ] && [ -n "${FAKE_ARM64-}" ] && echo "$FAKE_ARM64"
EOF
cat >"$shims/curl" <<'EOF'
#!/bin/sh
for a; do url=$a; done
case $url in
*/latest) printf '%s' "$FAKE_LATEST" ;;
https://api.github.com/meta) [ -z "${FAKE_API_DOWN-}" ] || exit 7 ;;
file://*) exec "$REAL_CURL" "$@" ;;
*) echo "curl shim: unexpected URL $url" >&2; exit 99 ;;
esac
EOF
# gh: `--version` names FAKE_GH_VERSION (default 2.107.0), and one older than 2.49 has no
# `attestation`; `auth token` exits FAKE_GH_AUTH (default 0); `attestation verify` exits 0 only for
# the repository, signer workflow and tag ref install.sh must bind, or 1 with FAKE_GH_VERIFY=fail.
cat >"$shims/gh" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >>"$GH_LOG"
v=${FAKE_GH_VERSION:-2.107.0}
case "$1 $2" in
"--version ") echo "gh version $v (2026-01-01)"; exit 0 ;;
"auth token") [ "${FAKE_GH_AUTH:-0}" = 0 ] && echo gho_fake; exit "${FAKE_GH_AUTH:-0}" ;;
"attestation verify") case $v in 2.[0-9].* | 2.[0-3][0-9].* | 2.4[0-8].*) echo "unknown command" >&2; exit 1 ;; esac ;;
*) exit 2 ;;
esac
[ "${FAKE_GH_VERIFY-}" != fail ] || { echo "gh shim: verification failed" >&2; exit 1; }
repo= workflow= ref= prev=
for a; do
	case $prev in --repo) repo=$a ;; --signer-workflow) workflow=$a ;; --source-ref) ref=$a ;; esac
	prev=$a
done
[ "$repo" = robosled/robosled ] &&
	[ "$workflow" = robosled/robosled/.github/workflows/release.yml ] &&
	[ "$ref" = "refs/tags/$FAKE_TAG" ] && exit 0
echo "gh shim: identity does not match: repo=$repo workflow=$workflow ref=$ref" >&2
exit 1
EOF
chmod 755 "$shims"/*

failed=0
t= # the current test's directory

# run_install [NO_GH=1] [VAR=value...] sh install.sh [arguments...]: runs install.sh with
# HOME=$t/home and the shims and the tools on PATH (gh's shim too, unless NO_GH=1); sets $out and
# $status.
run_install() {
	path=$shims:$tools
	if [ "$1" = NO_GH=1 ]; then
		shift
		mkdir -p "$t/nogh"
		for s in uname curl; do ln -sf "$shims/$s" "$t/nogh/$s"; done
		path=$t/nogh:$tools
	fi
	set +e
	out=$(env -i HOME="$t/home" PATH="$path" TMPDIR="$t/tmp" REAL_CURL="$real_curl" \
		GH_LOG="$t/gh.log" FAKE_TAG="$tag" FAKE_LATEST="https://github.com/robosled/robosled/releases/tag/$tag" \
		ROBOSLED_INSTALL_BASE="file://$release" "$@" 2>&1)
	status=$?
	set -e
}

fail() {
	printf '  FAIL: %s\n' "$*"
	printf '%s\n' "$out" | sed 's/^/    | /'
	failed=$((failed + 1))
}
installed() { [ -x "$t/bin/robosled" ] && [ "$("$t/bin/robosled")" = "robosled stub" ]; }
nothing_installed() { [ ! -e "$t/bin" ] || [ -z "$(ls -A "$t/bin")" ]; }
says() { printf '%s\n' "$out" | grep -qF -- "$1"; }

test_installs_into_to_dir() {
	run_install sh "$install_sh" --version "$tag" --to "$t/bin"
	[ "$status" = 0 ] || fail "exit $status"
	installed || fail "no working $t/bin/robosled"
	says "installed $t/bin/robosled ($tag)" || fail "the line does not name the directory"
}

test_bad_checksum_installs_nothing() {
	cp -R "$release" "$t/release"
	sum=$t/release/download/$tag/checksums.txt
	first=$(cut -c 1 "$sum")
	if [ "$first" = 0 ]; then repl=1; else repl=0; fi
	printf '%s%s\n' "$repl" "$(cut -c 2- "$sum")" >"$sum.new" && mv "$sum.new" "$sum"
	run_install ROBOSLED_INSTALL_BASE="file://$t/release" sh "$install_sh" --version "$tag" --to "$t/bin"
	[ "$status" != 0 ] || fail "exit 0 with a wrong checksum"
	nothing_installed || fail "installed despite a wrong checksum"
}

test_failed_attestation_installs_nothing() {
	run_install FAKE_GH_VERIFY=fail sh "$install_sh" --version "$tag" --to "$t/bin"
	[ "$status" != 0 ] || fail "exit 0 with a failed attestation"
	nothing_installed || fail "installed despite a failed attestation"
	says "gh shim: verification failed" || fail "gh's error is not shown"
}

test_attestation_binds_repo_workflow_and_tag() {
	run_install sh "$install_sh" --version "$tag" --to "$t/bin"
	[ "$status" = 0 ] || fail "exit $status"
	installed || fail "not installed"
	says "provenance verified" || fail "no verified line"
}

test_no_gh_installs_and_says_unchecked() {
	run_install NO_GH=1 sh "$install_sh" --version "$tag" --to "$t/bin"
	[ "$status" = 0 ] || fail "exit $status without gh"
	installed || fail "not installed without gh"
	says "provenance not checked: gh is not installed" || fail "no unchecked line"
}

test_logged_out_gh_installs_and_says_unchecked() {
	run_install FAKE_GH_AUTH=1 sh "$install_sh" --version "$tag" --to "$t/bin"
	[ "$status" = 0 ] || fail "exit $status with gh logged out"
	installed || fail "not installed with gh logged out"
	says "provenance not checked: gh is not logged in" || fail "no unchecked line"
	! grep -q '^attestation' "$t/gh.log" || fail "attestation verify was called without a token"
}

test_unreachable_github_installs_with_warning() {
	run_install FAKE_GH_VERIFY=fail FAKE_API_DOWN=1 sh "$install_sh" --version "$tag" --to "$t/bin"
	[ "$status" = 0 ] || fail "exit $status with GitHub's API down"
	installed || fail "not installed with GitHub's API down"
	says "warning: provenance could not be checked: GitHub's API did not answer" || fail "no warning"
	! says "provenance not checked" || fail "treated as logged out"
}

# A token holder can push a non-v tag and dispatch the release workflow on it: its provenance then
# names that tag (the gh shim's FAKE_TAG), so only the tag check stands in the way.
test_non_v_tag_refused() {
	run_install FAKE_TAG=x1.0.0 sh "$install_sh" --version x1.0.0 --to "$t/bin"
	[ "$status" != 0 ] || fail "--version x1.0.0 accepted"
	nothing_installed || fail "installed x1.0.0"
	run_install FAKE_TAG=nightly FAKE_LATEST=https://github.com/robosled/robosled/releases/tag/nightly \
		sh "$install_sh" --to "$t/bin"
	[ "$status" != 0 ] || fail "latest -> nightly accepted"
	nothing_installed || fail "installed nightly"
	run_install sh "$install_sh" --to "$t/bin"
	[ "$status" = 0 ] || fail "latest -> $tag: exit $status"
	installed || fail "latest -> $tag not installed"
}

test_unsupported_platform_refused() {
	run_install FAKE_UNAME_M=riscv64 sh "$install_sh" --version "$tag" --to "$t/bin"
	[ "$status" != 0 ] || fail "riscv64 accepted"
	nothing_installed || fail "installed on riscv64"
	says "Darwin arm64, Linux x86_64 and Linux aarch64" || fail "the supported list is not printed"
}

# An x86_64 shell under Rosetta gets the arm64 release; an Intel Mac has none.
test_rosetta_shell_installs_arm64() {
	run_install FAKE_UNAME_S=Darwin FAKE_ARM64=1 sh "$install_sh" --version "$tag" --to "$t/bin"
	[ "$status" = 0 ] || fail "exit $status under Rosetta"
	installed || fail "not installed under Rosetta"
	says "robosled_${tag#v}_darwin_arm64.tar.gz" || fail "not the arm64 archive"
	rm -rf "${t:?}/bin"
	run_install FAKE_UNAME_S=Darwin sh "$install_sh" --version "$tag" --to "$t/bin"
	[ "$status" != 0 ] || fail "an Intel Mac accepted"
	nothing_installed || fail "installed on an Intel Mac"
}

test_shasum_checks_without_sha256sum() {
	all_tools=$tools
	cp -R "$tools" "$t/tools"
	rm -f "$t/tools/sha256sum"
	tools=$t/tools
	run_install sh "$install_sh" --version "$tag" --to "$t/bin"
	tools=$all_tools
	[ "$status" = 0 ] || fail "exit $status with shasum only"
	installed || fail "not installed with shasum only"
}

# gh 2.45 (Ubuntu 24.04's) has no `attestation`; up to 2.101 it folds --source-ref's case and
# matches --signer-workflow by prefix. Neither is asked; both install as without gh.
test_old_gh_installs_and_says_unchecked() {
	for v in 2.45.0 2.101.0; do
		run_install FAKE_GH_VERSION=$v sh "$install_sh" --version "$tag" --to "$t/bin"
		[ "$status" = 0 ] || fail "exit $status with gh $v"
		installed || fail "not installed with gh $v"
		says "provenance not checked: gh is older than 2.102" || fail "no unchecked line with gh $v"
		! grep -q '^attestation' "$t/gh.log" || fail "attestation verify was called on gh $v"
		rm -rf "${t:?}/bin"
	done
}

# Review focus: ~/.local/bin missing and not on PATH.
test_missing_bin_dir_is_created_and_named() {
	mkdir -p "$t/home/.config/fish"
	for f in .profile .bashrc .bash_profile .zshrc .zprofile .config/fish/config.fish; do
		echo "# $f" >"$t/home/$f"
	done
	before=$(cd "$t/home" && cat .profile .bashrc .bash_profile .zshrc .zprofile .config/fish/config.fish | cksum)
	run_install sh "$install_sh" --version "$tag"
	after=$(cd "$t/home" && cat .profile .bashrc .bash_profile .zshrc .zprofile .config/fish/config.fish | cksum)
	[ "$status" = 0 ] || fail "exit $status"
	[ -x "$t/home/.local/bin/robosled" ] || fail "not installed into HOME/.local/bin"
	says "export PATH=\"$t/home/.local/bin:\$PATH\"" || fail "no PATH line"
	[ "$before" = "$after" ] || fail "a shell profile changed"
}

# Review focus: a reinstall while the old binary runs.
test_reinstall_replaces_atomically() {
	run_install sh "$install_sh" --version "$tag" --to "$t/bin"
	installed || fail "first install failed"
	"$t/bin/robosled" hold >/dev/null &
	pid=$!
	# shellcheck disable=SC2012 # the inode of a file this test named
	inode=$(ls -i "$t/bin/robosled" | awk '{ print $1 }')
	run_install sh "$install_sh" --version "$tag" --to "$t/bin"
	[ "$status" = 0 ] || fail "reinstall exit $status"
	# shellcheck disable=SC2012
	[ "$(ls -i "$t/bin/robosled" | awk '{ print $1 }')" != "$inode" ] || fail "replaced in place (same inode)"
	kill -0 "$pid" 2>/dev/null || fail "the running binary died"
	kill "$pid" 2>/dev/null || true
	wait "$pid" 2>/dev/null || true
	[ "$(ls -A "$t/bin")" = robosled ] || fail "left in the directory: $(ls -A "$t/bin")"
}

all="installs_into_to_dir bad_checksum_installs_nothing failed_attestation_installs_nothing
attestation_binds_repo_workflow_and_tag no_gh_installs_and_says_unchecked
logged_out_gh_installs_and_says_unchecked old_gh_installs_and_says_unchecked
unreachable_github_installs_with_warning non_v_tag_refused
unsupported_platform_refused rosetta_shell_installs_arm64 shasum_checks_without_sha256sum
missing_bin_dir_is_created_and_named reinstall_replaces_atomically"
# shellcheck disable=SC2086 # one test name per word
[ $# -gt 0 ] || set -- $all
red=0
for name; do
	t=$work/$name
	mkdir -p "$t/home" "$t/tmp"
	: >"$t/gh.log"
	failed_before=$failed
	"test_$name"
	[ -z "$(ls -A "$t/tmp")" ] || fail "install.sh left a temporary directory"
	if [ "$failed" = "$failed_before" ]; then
		echo "ok   $name"
	else
		echo "FAIL $name"
		red=$((red + 1))
	fi
done
echo "$# tests, $red failed"
[ "$red" = 0 ]
