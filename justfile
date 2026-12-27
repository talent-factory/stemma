# Stemma — task runner (version control system in Rust)
#
# Prereqs:
#   just ≥ 1.18 (brew install just)   ·   Rust toolchain (rustup)   ·   OpenSSH ssh-keygen (signing tests)   ·   ConTeXt (for the book)
#
# List all recipes by group:   `just`
# Single group:                `just --list | grep -A99 '\[Quality\]'`

set dotenv-load            # loads .env into the recipe environment (if present)
set shell := ["bash", "-uc"]
set positional-arguments

docs_dir := "docs"

# The tests that sign with `ssh-keygen` fail, instead of skipping themselves, when it is missing.
export STEMMA_REQUIRE_SSH_KEYGEN := "1"

# The version of the workspace, from `Cargo.toml` (the only place where it is written).
version := `sed -n '/^\[workspace.package\]/,/^\[/{s/^version = "\(.*\)"/\1/p;}' Cargo.toml`

# Default: grouped recipe list (file order preserved).
default:
    @just --list --unsorted

# ─────────────────────────── Development ───────────────────────────────────

# Use the versioned Git hooks of `.githooks/` (the check of the commit message) in this clone.
[group('Development')]
hooks:
    git config core.hooksPath .githooks

# Build the whole workspace (debug).
[group('Development')]
build:
    cargo build --workspace

# Build the whole workspace (release).
[group('Development')]
build-release:
    cargo build --workspace --release

# Run the CLI.  Usage:  just run init   (without arguments it shows the help)
[group('Development')]
run *args:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ "$#" -eq 0 ]; then set -- --help; fi
    cargo run -p stemma-cli -- "$@"

# Install the CLI as `stemma` into the Cargo bin directory.
[group('Development')]
install:
    cargo install --path crates/stemma-cli --locked

# Fast type check without code generation.
[group('Development')]
check:
    cargo check --workspace --all-targets

# ─────────────────────────── Quality ──────────────────────────────────────

# Run tests.
[group('Quality')]
test:
    cargo test --workspace

# Run the linter (clippy, warnings as errors).
[group('Quality')]
lint:
    cargo clippy --workspace --all-targets -- -D warnings
    # Without the dev-dependency that turns on `fault-injection`, as `cargo install` builds them.
    cargo clippy -p stemma-core --all-targets -- -D warnings
    cargo clippy -p stemma-api --all-targets -- -D warnings
    cargo clippy -p stemma-cli -- -D warnings

# Format code (rustfmt).
[group('Quality')]
format:
    cargo fmt --all

# Check formatting without modifying files.
[group('Quality')]
format-check:
    cargo fmt --all -- --check

# Check that the documentation of the crates builds without a warning (broken links, links to
# private items).
[group('Quality')]
doc-check:
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps

# Check that the lines of the documentation sources that differ from `main` hold at most 100
# characters and end without a space. Verbatim blocks, code fences, and tables are exempt. The
# lines of the existing chapters that no change touches are left alone.
[group('Quality')]
doc-lines:
    #!/usr/bin/env bash
    set -euo pipefail
    base=$(git merge-base HEAD origin/main 2>/dev/null || git merge-base HEAD main 2>/dev/null || true)
    if [ -z "$base" ]; then
        echo "doc-lines: no main branch to compare with, skipped"
        exit 0
    fi
    status=0
    while IFS= read -r file; do
        [ -f "$file" ] || continue
        # The added line ranges of the file as "start count" pairs; a count of 0 is a pure deletion.
        ranges=$(git diff -U0 "$base" -- "$file" |
            sed -nE 's/^@@ .* \+([0-9]+)(,([0-9]+))? @@.*/\1 \3/p')
        RANGES="$ranges" awk -v file="$file" '
            BEGIN {
                n = split(ENVIRON["RANGES"], r, "\n")
                for (i = 1; i <= n; i++) {
                    split(r[i], p, " ")
                    count = (p[2] == "") ? 1 : p[2]
                    for (k = 0; k < count; k++) added[p[1] + k] = 1
                }
            }
            # A fence ends only at a fence, a block only at its stop command; a marker counts
            # only at the start of a line, and \\startxtablehead and the like are not blocks.
            fence { if (/^```/) fence = 0; next }
            block { if (/^[ \t]*\\stop(typing|xtable)([^a-zA-Z]|$)/) block = 0; next }
            /^```/ { fence = 1; next }
            # A block that stops on its own start line opens nothing.
            /^[ \t]*\\start(typing|xtable)([^a-zA-Z]|$)/ {
                block = !/\\stop(typing|xtable)([^a-zA-Z]|$)/; next
            }
            /^[ \t]*\|/ { next }
            (FNR in added) && length($0) > 100 {
                printf "%s:%d: %d characters, at most 100\n", file, FNR, length($0); bad = 1
            }
            (FNR in added) && /[ \t]$/ {
                printf "%s:%d: trailing whitespace\n", file, FNR; bad = 1
            }
            END { exit bad }
        ' "$file" || status=1
    done < <(git diff --name-only --diff-filter=AMR "$base" -- 'docs/*.tex' 'docs/*.md')
    exit $status

# Fail when Git tracks a leftover of an editor or a patch tool (*.bak, *.orig, *.rej, *.swp).
[group('Quality')]
stray-files:
    #!/usr/bin/env bash
    set -euo pipefail
    stray=$(git ls-files -- '*.bak' '*.orig' '*.rej' '*.swp')
    if [ -n "$stray" ]; then
        echo "stray files are tracked:" >&2
        echo "$stray" >&2
        exit 1
    fi

# Check the references of the book to its glossary and decisions: every ADR has an entry, every
# entry is used, every \gl and \adr names an entry, and no chapter writes an ADR as plain text.
# Every glossary entry is a term of GLOSSARY.md with its German term (or one part of it where a
# comma separates two forms), and no file under docs/ cites a decision of the hub.
[group('Quality')]
book-refs:
    python3 scripts/check-book-refs.py

# All CI checks: format, lint, documentation, line length, book references, stray files, tests.
[group('Quality')]
ci: format-check lint doc-check doc-lines book-refs stray-files test

# Fuzz one strict reader, or the line merge, for SECONDS seconds: tree, commit, commit2, actor, index,
# entry, journal, policy, protocol, or merge_lines.
# Needs nightly and cargo-fuzz (rustup toolchain install nightly; cargo install cargo-fuzz
# --locked), so it is not part of `ci`. New inputs go to fuzz/corpus/TARGET, a finding to
# fuzz/artifacts/TARGET; fuzz/seeds/TARGET holds the inputs that the fuzzer starts from.
# An input that takes longer than ten seconds is a finding, so that a hang cannot use up the run.
[group('Quality')]
fuzz target seconds="300":
    mkdir -p fuzz/corpus/{{target}}
    cargo +nightly fuzz run {{target}} fuzz/corpus/{{target}} fuzz/seeds/{{target}} -- \
        -max_total_time={{seconds}} -timeout=10

# Fuzz every target in turn, SECONDS seconds each (see `fuzz`). Every target runs; the
# recipe fails at the end if one of them failed, and names those.
[group('Quality')]
fuzz-all seconds="60":
    #!/usr/bin/env bash
    set -uo pipefail
    trap 'exit 130' INT
    failed=()
    for target in tree commit commit2 actor index entry journal policy protocol merge_lines; do
        "{{just_executable()}}" fuzz "$target" {{seconds}} || failed+=("$target")
    done
    if (( ${#failed[@]} > 0 )); then
        echo "fuzzing failed for: ${failed[*]}" >&2
        exit 1
    fi

# Test coverage summary (needs `cargo install cargo-llvm-cov --locked`).
[group('Quality')]
coverage:
    cargo llvm-cov --workspace

# Test coverage as an HTML report in target/llvm-cov/html, opened in the browser.
[group('Quality')]
coverage-html:
    cargo llvm-cov --workspace --html --open

# Check the dependency tree: known vulnerabilities, licenses, bans, and sources (see `deny.toml`;
# needs `cargo install cargo-audit cargo-deny --locked`).
[group('Quality')]
deps:
    cargo audit
    cargo deny check

# Check the Rust code against the norma rules of `norma/rule-packs/` (needs `norma` on the PATH).
# Builds a fresh database on every run. Files under `tests/` are left out (see `norma/README.md`).
# A non-zero exit code means that a rule of severity warning or error was violated; the recipe is
# not part of `just ci`.
[group('Quality')]
norma:
    rm -f target/norma.db
    norma import norma/rule-packs --db target/norma.db > /dev/null
    git ls-files -z '*.rs' ':!:**/tests/**' | xargs -0 -r norma validate --language rust --db target/norma.db

# Check before a release that the tag, `Cargo.toml`, and the program name the same version (the
# book takes it from `Cargo.toml` as well), and that the program has no fault injection. Call it
# with the tag: `just release-check v0.5.0`.
[group('Release')]
release-check tag:
    #!/usr/bin/env bash
    set -euo pipefail
    [ "{{tag}}" = "v{{version}}" ] || {
        echo "tag {{tag}} does not match Cargo.toml: expected v{{version}}" >&2
        exit 1
    }
    shown=$(cargo run --quiet -p stemma-cli -- --version)
    [ "$shown" = "stemma {{version}}" ] || {
        echo "stemma --version prints '$shown', expected 'stemma {{version}}'" >&2
        exit 1
    }
    # `cargo run` builds the program without the feature `fault-injection`, so it must ignore
    # `STEMMA_FAULT`; with the feature, the value `bogus` makes its first file system call panic
    # (tests/status.rs proves that a build with the feature does).
    manifest="$PWD/Cargo.toml"
    scratch=$(mktemp -d)
    if ! output=$(cd "$scratch" && STEMMA_FAULT=bogus cargo run --quiet --manifest-path "$manifest" \
        -p stemma-cli -- init --actor "human release" 2>&1); then
        rm -rf "$scratch"
        case "$output" in
            *STEMMA_FAULT:*) echo "the program reads STEMMA_FAULT: it has fault injection" >&2 ;;
            *) echo "stemma init failed with STEMMA_FAULT=bogus: $output" >&2 ;;
        esac
        exit 1
    fi
    rm -rf "$scratch"
    echo "ok: {{tag}} = Cargo.toml = $shown"
    # The notes of the release carry the section 'Stemma history' (CLAUDE.md, section Releases).
    # The check needs the release as a draft or published. Run the recipe again after the draft
    # exists and before it is published; until then, and without `gh`, it only prints a hint and
    # the human stays responsible. It only reads: it never edits the release.
    if ! command -v gh >/dev/null 2>&1; then
        echo "hint: gh not found; check by hand that the notes of {{tag}} have the section 'Stemma history'"
    else
        err=$(mktemp)
        if notes=$(gh release view "{{tag}}" --json body --jq .body 2>"$err"); then
            rm -f "$err"
            # Only the text under the heading, up to the next heading, counts as the section.
            section=$(awk '/^#+ +Stemma history[[:space:]]*$/ { on = 1; next } /^#/ { on = 0 } on' <<<"$notes")
            grep -qE '^#+ +Stemma history[[:space:]]*$' <<<"$notes" || {
                echo "the notes of {{tag}} lack the section 'Stemma history'" >&2
                exit 1
            }
            grep -qE '^anchor [0-9]+:' <<<"$section" || {
                echo "the section 'Stemma history' of {{tag}} has no line 'anchor <entry>:...'" >&2
                exit 1
            }
            if grep -qF 'Not part of this release' <<<"$notes"; then
                echo "the notes of {{tag}} still contain 'Not part of this release'" >&2
                exit 1
            fi
            echo "ok: the notes of {{tag}} have the section 'Stemma history'"
        elif grep -qi 'release not found' "$err"; then
            rm -f "$err"
            echo "hint: no release {{tag}} (draft or published) found; after creating it, run this recipe again to check the section 'Stemma history'"
        else
            echo "gh release view {{tag}} failed: $(cat "$err")" >&2
            rm -f "$err"
            exit 1
        fi
    fi

# ─────────────────────────── Documentation ─────────────────────────────────

# Build API documentation (rustdoc) and open it in the browser.
[group('Documentation')]
rustdoc:
    cargo doc --workspace --no-deps --open

# Convert the SVG figures of the book to PDF (needs rsvg-convert: brew install librsvg).
[group('Documentation')]
figures:
    #!/usr/bin/env bash
    set -euo pipefail
    for svg in {{docs_dir}}/images/src/*.svg; do
        [ -e "$svg" ] || continue
        rsvg-convert --format=pdf --output="{{docs_dir}}/images/$(basename "${svg%.svg}").pdf" "$svg"
    done

# Build the book (ConTeXt → docs/main.pdf); fails on an unknown reference in main.log.
# The ADR links of the book point to the tag `v<version>` when HEAD carries it (the build of a
# release), and to `main` otherwise, where a new ADR has no tag yet. STEMMA_ADR_REF in the
# environment overrides the choice. The recipe prints the ref it uses, and warns when the tag
# is not known locally (a tag made on GitHub needs `git fetch --tags` first).
[group('Documentation')]
book: figures
    #!/usr/bin/env bash
    set -euo pipefail
    ref="${STEMMA_ADR_REF:-}"
    if [ -z "$ref" ]; then
        if git tag --points-at HEAD | grep -qxF "v{{version}}"; then ref="v{{version}}"; else ref=main; fi
        if ! git rev-parse -q --verify "refs/tags/v{{version}}" >/dev/null; then
            echo "book: warning: tag v{{version}} is not known locally; run 'git fetch --tags' before the book of a release" >&2
        fi
    fi
    echo "book: the ADR links point to $ref"
    cd {{docs_dir}}
    STEMMA_VERSION={{version}} STEMMA_ADR_REF="$ref" context --nonstopmode main.tex
    if grep -n "unknown reference" main.log; then echo "main.log: unknown references" >&2; exit 1; fi

# Build the book and open the PDF.
[group('Documentation')]
book-open: book
    open {{docs_dir}}/main.pdf

# Rebuild the book on changes (requires fswatch).
[group('Documentation')]
book-watch:
    fswatch -o {{docs_dir}}/main.tex | xargs -n1 -I{} just book

# Remove ConTeXt intermediate files of the book.
[group('Documentation')]
book-clean:
    cd {{docs_dir}} && rm -f *.log *.tuc *.tua *.top *.pdf

# ─────────────────────────── Stemma ───────────────────────────────────

# After a `git pull` or a merge on `main`: track the files that Git tracks, Stemma does not, and
# `.stemmaignore` does not exclude, then commit if anything changed
# (docs/agents/stemma-alongside-git.md). Needs `stemma` on the PATH (or `STEMMA_BIN`), `jq`, and
# a human `STEMMA_ACTOR`. Not part of `ci`.
# Bring the Stemma history of the root in line with Git (human only, in the root).
[group('Stemma')]
stemma-sync:
    scripts/stemma-sync.sh

# ─────────────────────────── Misc ─────────────────────────────────────

# Clean build artifacts and caches.
[group('Misc')]
clean: book-clean
    cargo clean
