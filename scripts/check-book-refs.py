#!/usr/bin/env python3
"""Checks the references of the book to its glossary and decisions (STEMMA-462).

Usage: check-book-refs.py [ROOT]

ROOT is the root of the repository (default: the current directory). The script checks:

- every ADR in adr/ has exactly one entry \\decision in docs/chapters/14-decisions.tex that
  names its number and file, and every entry names an ADR that exists;
- every key of \\glossaryentry in docs/glossary.tex is declared once and is a term of
  GLOSSARY.md, mapped as the script's key_of maps it (lower case, every run of other
  characters a hyphen);
- every \\gl and every \\adr in the chapters names an entry;
- every entry is used at least once in the text, the chapters other than the two appendices,
  so that it lists pages of the text;
- the appendices (13-glossary.tex, 14-decisions.tex, and docs/glossary.tex) use neither \\gl
  nor \\adr, because such a use would list the appendix among the pages of the text;
- no chapter and no appendix writes an ADR as plain text, such as `ADR-011`, where \\adr{011}
  belongs. Comments, \\type{...}, verbatim blocks, the file names of the decisions, and the
  links between decisions (\\goto{ADR-nnn}[adr:nnn], with the same number twice) are exempt.

It prints one line per finding and exits with 1 if there is one.
"""

import pathlib
import re
import sys

ROOT = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else ".")
DOCS = ROOT / "docs"
DECISIONS = DOCS / "chapters" / "14-decisions.tex"
GLOSSARY_TEX = DOCS / "glossary.tex"
GLOSSARY_MD = ROOT / "GLOSSARY.md"
APPENDICES = [DOCS / "chapters" / "13-glossary.tex", DECISIONS, GLOSSARY_TEX]
CHAPTERS = [p for p in sorted((DOCS / "chapters").glob("*.tex")) if p not in APPENDICES]

# A use of a macro. TeX skips spaces and a line break before the argument.
GL = re.compile(r"\\gl\s*(?:\[([^\]]*)\]|\{([^}]*)\})")
ADR = re.compile(r"\\adr\s*\{([^}]*)\}")
# Exempt from the plain check: the file of a decision, and the link of one decision to another.
EXEMPT = re.compile(r"file=ADR-\d{3}-[\w.-]+|\\goto\{ADR-(\d{3})\}\[adr:\1\]")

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


def line_of(text, match):
    return text.count("\n", 0, match.start()) + 1


def plain_adrs(path, text):
    """Report every plain ADR-nnn of a prose text."""
    for m in re.finditer(r"ADR-\d{3}", EXEMPT.sub(lambda e: " " * len(e.group(0)), text)):
        adr = m.group(0)
        findings.append(f"{path}:{line_of(text, m)}: plain {adr}, use \\adr{{{adr[4:]}}}")


# Decisions: one entry per file in adr/.
adr_files = {p.name[4:7]: p.name for p in (ROOT / "adr").glob("ADR-[0-9][0-9][0-9]-*.md")}
decisions = {}
for m in re.finditer(r"\\decision\[(.*?)\]", DECISIONS.read_text(), re.S):
    number = re.search(r"number=(\d{3})", m.group(1))
    file = re.search(r"file=([^,\s\]]+)", m.group(1))
    if not number or not file:
        findings.append(f"{DECISIONS}: an entry without number or file: {m.group(1)[:60]}")
        continue
    if number.group(1) in decisions:
        findings.append(f"{DECISIONS}: a second entry for ADR-{number.group(1)}")
    decisions[number.group(1)] = file.group(1)
for number, name in sorted(adr_files.items()):
    if number not in decisions:
        findings.append(f"{DECISIONS}: no entry for adr/{name}")
    elif decisions[number] != name:
        findings.append(f"{DECISIONS}: ADR-{number} names {decisions[number]}, not {name}")
for number in sorted(set(decisions) - set(adr_files)):
    findings.append(f"{DECISIONS}: ADR-{number} has no file in adr/")

# Glossary: every key is declared once and is a term of GLOSSARY.md.
terms = {key_of(t) for t in re.findall(r"^\*\*(.+?)\*\*:", GLOSSARY_MD.read_text(), re.M)}
entries = set()
for key in re.findall(r"\\glossaryentry\{([^}]*)\}", GLOSSARY_TEX.read_text()):
    if key in entries:
        findings.append(f"{GLOSSARY_TEX}: a second entry for {key}")
    if key not in terms:
        findings.append(f"{GLOSSARY_TEX}: the key {key} is no term of GLOSSARY.md")
    entries.add(key)

# The appendices: no use of a macro, no plain ADR.
for appendix in APPENDICES:
    text = prose(appendix.read_text())
    for m in list(GL.finditer(text)) + list(ADR.finditer(text)):
        findings.append(f"{appendix}:{line_of(text, m)}: {m.group(0)} in an appendix")
    plain_adrs(appendix, text)

# The uses in the text.
used_terms, used_adrs = set(), set()
for chapter in CHAPTERS:
    text = prose(chapter.read_text())
    for m in GL.finditer(text):
        key = m.group(1) or m.group(2)
        used_terms.add(key)
        if key not in entries:
            findings.append(f"{chapter}:{line_of(text, m)}: \\gl names no entry: {key}")
    for m in ADR.finditer(text):
        used_adrs.add(m.group(1))
        if m.group(1) not in decisions:
            findings.append(f"{chapter}:{line_of(text, m)}: \\adr names no decision: {m.group(1)}")
    plain_adrs(chapter, text)

for key in sorted(entries - used_terms):
    findings.append(f"{GLOSSARY_TEX}: the entry {key} is not used in any chapter")
for number in sorted(set(decisions) - used_adrs):
    findings.append(f"{DECISIONS}: ADR-{number} is not referenced in any chapter")

for finding in findings:
    print(finding)
sys.exit(1 if findings else 0)
