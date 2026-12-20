#!/usr/bin/env python3
"""Checks the references of the book to its glossary and decisions (STEMMA-462).

Usage: check-book-refs.py [ROOT]

ROOT is the root of the repository (default: the current directory). The script checks:

- every ADR in adr/ has an entry \\decision in docs/chapters/14-decisions.tex that names its
  number and file, and every entry names an ADR that exists;
- every key of \\glossaryentry in docs/glossary.tex is a term of GLOSSARY.md, in lower case with
  hyphens for spaces;
- every \\gl and every \\adr in the chapters names an entry;
- every entry is used at least once, so that it lists its pages;
- no chapter writes an ADR as plain text, such as `ADR-011`, where \\adr{011} belongs. Comments,
  \\type{...}, verbatim blocks, the file names of the decisions, and the links between decisions
  (\\goto{ADR-nnn}[adr:nnn]) are exempt.

It prints one line per finding and exits with 1 if there is one.
"""

import pathlib
import re
import sys

ROOT = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else ".")
CHAPTERS = sorted((ROOT / "docs" / "chapters").glob("*.tex"))
DECISIONS = ROOT / "docs" / "chapters" / "14-decisions.tex"
GLOSSARY_TEX = ROOT / "docs" / "glossary.tex"
GLOSSARY_MD = ROOT / "GLOSSARY.md"

findings = []


def key_of(term):
    """The key of a term of GLOSSARY.md: lower case, hyphens for everything else."""
    return re.sub(r"[^a-z0-9]+", "-", term.lower()).strip("-")


def prose(text):
    """The text without comments, verbatim blocks, and \\type{...}, line numbers kept."""
    text = re.sub(
        r"\\starttyping.*?\\stoptyping",
        lambda m: "\n" * m.group(0).count("\n"),
        text,
        flags=re.S,
    )
    text = re.sub(r"\\type\{[^}]*\}", "", text)
    return re.sub(r"(?<!\\)%.*", "", text)


# Decisions: one entry per file in adr/.
adr_files = {p.name[4:7]: p.name for p in (ROOT / "adr").glob("ADR-[0-9][0-9][0-9]-*.md")}
decisions = {}
for m in re.finditer(r"\\decision\[(.*?)\]", DECISIONS.read_text(), re.S):
    number = re.search(r"number=(\d{3})", m.group(1))
    file = re.search(r"file=([^,\s\]]+)", m.group(1))
    if not number or not file:
        findings.append(f"{DECISIONS}: an entry without number or file: {m.group(1)[:60]}")
        continue
    decisions[number.group(1)] = file.group(1)
for number, name in sorted(adr_files.items()):
    if number not in decisions:
        findings.append(f"{DECISIONS}: no entry for adr/{name}")
    elif decisions[number] != name:
        findings.append(f"{DECISIONS}: ADR-{number} names {decisions[number]}, not {name}")
for number in sorted(set(decisions) - set(adr_files)):
    findings.append(f"{DECISIONS}: ADR-{number} has no file in adr/")

# Glossary: every key is a term of GLOSSARY.md.
terms = {key_of(t) for t in re.findall(r"^\*\*(.+?)\*\*:", GLOSSARY_MD.read_text(), re.M)}
entries = re.findall(r"\\glossaryentry\{([^}]*)\}", GLOSSARY_TEX.read_text())
for key in entries:
    if key not in terms:
        findings.append(f"{GLOSSARY_TEX}: the key {key} is no term of GLOSSARY.md")

# Uses in the chapters.
used_terms, used_adrs = set(), set()
for chapter in CHAPTERS:
    text = prose(chapter.read_text())
    for number, line in enumerate(text.split("\n"), 1):
        for key in re.findall(r"\\gl(?:\[([^\]]*)\]|\{([^}]*)\})", line):
            key = key[0] or key[1]
            used_terms.add(key)
            if key not in entries:
                findings.append(f"{chapter}:{number}: \\gl names no entry: {key}")
        for adr in re.findall(r"\\adr\{([^}]*)\}", line):
            used_adrs.add(adr)
            if adr not in decisions:
                findings.append(f"{chapter}:{number}: \\adr names no decision: {adr}")
        # The file of a decision and the link of one decision to another (\goto{ADR-nnn}[adr:nnn],
        # which an entry of the appendix uses so that it does not count as a page of the text).
        plain = re.sub(r"file=ADR-\d{3}-[\w.-]+|\\goto\{ADR-\d{3}\}\[adr:\d{3}\]", "", line)
        for adr in re.findall(r"ADR-\d{3}", plain):
            findings.append(f"{chapter}:{number}: plain {adr}, use \\adr{{{adr[4:]}}}")

for key in entries:
    if key not in used_terms:
        findings.append(f"{GLOSSARY_TEX}: the entry {key} is not used in any chapter")
for number in sorted(decisions):
    if number not in used_adrs:
        findings.append(f"{DECISIONS}: ADR-{number} is not referenced in any chapter")

for finding in findings:
    print(finding)
sys.exit(1 if findings else 0)
