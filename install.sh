#!/bin/sh
# Installs the robosled release for this machine into ~/.local/bin (or --to DIR), never with sudo:
#
#   curl -fsSL https://raw.githubusercontent.com/robosled/robosled/v1.1.0/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/robosled/robosled/v1.1.0/install.sh | sh -s -- --version v1.0.0 --to DIR
#
# It checks the archive twice before installing it:
#
# - Its SHA-256 against the release's checksums.txt. A convenience, against a truncated or corrupted
#   download: checksums.txt comes from the same release as the archive, so whoever can replace one
#   can replace both.
# - Its build provenance, with `gh attestation verify`. The control. Its anchor is GitHub's
#   Sigstore-signed provenance whose identity binds the repository robosled/robosled, the workflow
#   .github/workflows/release.yml and the source ref refs/tags/<the tag installed>, the identity the
#   release workflow's own publish job verifies. Someone who can replace a release asset (a leaked
#   release-upload token) cannot produce it: only a run of that workflow signs it, and a run
#   dispatched on a branch carries refs/heads/..., which does not match. Only an admin can create or
#   move a v* tag (the repository's tag ruleset), and this script installs only a tag matching
#   v[0-9]*, so a run on any other tag does not match either. Out of scope: whoever can change this
#   script itself where it is fetched from (the docs name a release tag, which only an admin can
#   move and whose name no branch can take), or a network path that can serve a different one; no
#   check inside the script stops them, and blocking GitHub's API needs that same path.
#   Provenance shows where an archive was built, not that it is the newest: a token that can edit
#   releases can mark an older release latest, and that release still verifies. --version pins one.
#   The anchor holds only with gh 2.102.0 or newer: older ones have no attestation command (before
#   2.68 no --source-ref), or compare --source-ref without case and match --signer-workflow by
#   prefix, so a V1.0.0 tag, outside the v* ruleset, would pass for v1.0.0. They are not asked.
#   It refuses when gh checks and the provenance does not match. It never refuses a user it cannot
#   check for: without gh, with a gh older than 2.102.0 or one that holds no token, it installs and
#   says the provenance was not checked; when GitHub's API does not answer, it installs with a
#   warning that it could not be.
#
# ROBOSLED_INSTALL_BASE replaces https://github.com/robosled/robosled/releases, for tests only.
set -eu

say() { printf '%s\n' "$*"; }
die() {
	printf 'install.sh: %s\n' "$*" >&2
	exit 1
}

# curl over https only; the tests' file:// base too.
fetch() { curl --proto "=https${ROBOSLED_INSTALL_BASE:+,file}" --proto-redir =https "$@"; }
gh_checks() {
	gh --version 2>/dev/null | awk 'NR == 1 { split($3, v, "."); ok = v[1] > 2 || (v[1] == 2 && v[2] >= 102) }
		END { exit !ok }'
}

# Called on the last line, so a download cut short runs nothing.
main() {
	repo=robosled/robosled
	base=${ROBOSLED_INSTALL_BASE:-https://github.com/$repo/releases}
	to=$HOME/.local/bin
	version=

	while [ $# -gt 0 ]; do
		case $1 in
		--version | --to)
			[ $# -ge 2 ] || die "$1 wants a value"
			if [ "$1" = --version ]; then version=$2; else to=$2; fi
			shift 2
			;;
		-h | --help)
			say "usage: install.sh [--version vX.Y.Z] [--to DIR]"
			say "Installs robosled from github.com/$repo's releases into DIR (default ~/.local/bin)."
			exit 0
			;;
		*) die "unknown argument: $1 (usage: install.sh [--version vX.Y.Z] [--to DIR])" ;;
		esac
	done

	machine=$(uname -m)
	# A Rosetta shell on Apple silicon says x86_64; the arm64 binary runs there.
	if [ "$(uname -s) $machine" = "Darwin x86_64" ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null)" = 1 ]; then
		machine=arm64
	fi
	case "$(uname -s) $machine" in
	"Darwin arm64") system=darwin_arm64 ;;
	"Linux x86_64") system=linux_amd64 ;;
	"Linux aarch64" | "Linux arm64") system=linux_arm64 ;;
	*) die "no release for $(uname -s) $machine; there are releases for Darwin arm64, Linux x86_64 and Linux aarch64" ;;
	esac

	if [ -z "$version" ]; then
		# The latest release's page redirects to .../releases/tag/<tag>.
		url=$(fetch -fsSLI -o /dev/null -w '%{url_effective}' "$base/latest") ||
			die "could not find the latest release at $base/latest"
		version=${url##*/}
	fi
	case $version in
	v[0-9]*) ;;
	*) die "not a release tag: '$version' (want v followed by the version, such as v1.0.0)" ;;
	esac
	case $version in
	*[!A-Za-z0-9.+-]*) die "not a release tag: '$version'" ;;
	esac

	new=
	tmp=$(mktemp -d "${TMPDIR:-/tmp}/robosled-install.XXXXXX")
	trap 'rm -rf "$tmp"; [ -z "$new" ] || rm -f "$new"' EXIT
	trap 'exit 1' HUP INT TERM

	archive=robosled_${version#v}_$system.tar.gz
	say "downloading $archive ($version)"
	fetch -fsSL -o "$tmp/$archive" "$base/download/$version/$archive" || die "could not download $base/download/$version/$archive"
	fetch -fsSL -o "$tmp/checksums.txt" "$base/download/$version/checksums.txt" || die "could not download $version's checksums.txt"

	want=$(awk -v a="$archive" '$2 == a || $2 == "*" a { print $1 }' "$tmp/checksums.txt")
	if command -v sha256sum >/dev/null 2>&1; then
		got=$(sha256sum "$tmp/$archive" | cut -d ' ' -f 1)
	else
		got=$(shasum -a 256 "$tmp/$archive" | cut -d ' ' -f 1)
	fi
	if [ -z "$want" ] || [ "$got" != "$want" ]; then
		die "$archive's SHA-256 is $got, checksums.txt says '$want'; nothing installed"
	fi

	if ! command -v gh >/dev/null 2>&1; then
		provenance="provenance not checked: gh is not installed (https://cli.github.com checks it)"
	elif ! gh_checks; then
		provenance="provenance not checked: gh is older than 2.102 (a newer gh checks it)"
	elif ! gh auth token >/dev/null 2>&1; then
		provenance="provenance not checked: gh is not logged in (gh auth login checks it)"
	elif gh attestation verify "$tmp/$archive" --repo "$repo" \
		--signer-workflow "$repo/.github/workflows/release.yml" \
		--source-ref "refs/tags/$version" >"$tmp/gh.out" 2>&1; then
		provenance="provenance verified: built by $repo's release workflow from tag $version"
	elif ! fetch -fsS -o /dev/null https://api.github.com/meta 2>/dev/null; then
		cat "$tmp/gh.out" >&2
		provenance="warning: provenance could not be checked: GitHub's API did not answer"
	else
		cat "$tmp/gh.out" >&2
		die "gh could not verify that $repo's release workflow built $archive from tag $version (its error is above); nothing installed"
	fi

	tar -xzf "$tmp/$archive" -C "$tmp" robosled
	mkdir -p "$to"
	to=$(cd "$to" && pwd)
	# A file written in the same directory, then renamed over the old binary: a running robosled keeps
	# its file, and no reader ever sees half a binary.
	new=$to/.robosled.new.$$
	cp "$tmp/robosled" "$new"
	chmod 755 "$new"
	mv -f "$new" "$to/robosled"
	new=

	say "$provenance"
	say "installed $to/robosled ($version)"
	case ":$PATH:" in
	*":$to:"*) ;;
	*)
		say "$to is not on your PATH; add this line to your shell's profile:"
		say "  export PATH=\"$to:\$PATH\""
		;;
	esac
}

main "$@"
