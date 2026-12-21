#!/usr/bin/env python3
"""Checks the references of the book to its glossary and decisions (STEMMA-462, STEMMA-459).

Usage: check-book-refs.py [ROOT]

ROOT is the root of the repository (default: the current directory). The script checks:

- every ADR in adr/ has exactly one entry \\decision in docs/chapters/14-decisions.tex that
  names its number and file, and every entry names an ADR that exists;
- every key of \\glossaryentry in docs/glossary.tex is declared once and is a term of
  GLOSSARY.md, mapped as the script's key_of maps it (lower case, every run of other
  characters a hyphen);
- the German term of every entry is the one that GLOSSARY.md names in parentheses at the end of
  the definition of its term, or one of its parts separated by a comma; the case and line breaks
  do not count. A term of GLOSSARY.md that the book lists must name a German term. Comments of
  docs/glossary.tex are left out, so a commented entry is no entry;
- every \\gl and every \\adr in the chapters and in docs/main.tex names an entry;
- every entry is used at least once in the text, the chapters other than the two appendices,
  so that it lists pages of the text. The command line reference (12-cli-reference.tex) is an
  appendix of the book but counts as text: it explains the commands and their decisions;
- the appendices (13-glossary.tex, 14-decisions.tex, and docs/glossary.tex) use neither \\gl
  nor \\adr, because such a use would list the appendix among the pages of the text;
- no chapter, no appendix, and not docs/main.tex writes an ADR as plain text, such as `ADR-011`,
  `ADR~011`, `ADR--011`, `ADR\\,011`, or `ADR 11` (also across a line break), where \\adr{011}
  belongs. Comments, \\type{...}, verbatim blocks, and
  the file names of the decisions are exempt, and in an appendix the links between decisions
  (\\goto{ADR-nnn}[adr:nnn], with the same number twice);
- no file under docs/ (.tex, .md, .bib, .svg; the agent guides in docs/agents included) and not
  GLOSSARY.md names a decision of the hub, neither with the macro \\hubadr nor as a plain
  HUB-ADR in any case or with a space, tie, or dash between the words, comments included:
  Stemma is public, and its book cites only the decisions in adr/. A file that is not UTF-8 is
  a finding as well.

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
# The text: the chapters other than the appendices, and the prose of main.tex.
CHAPTERS = [p for p in sorted((DOCS / "chapters").glob("*.tex")) if p not in APPENDICES]
CHAPTERS.append(DOCS / "main.tex")

# A use of a macro. TeX skips spaces and a line break before the argument. \gl takes an optional
# key in brackets and a braced argument; an empty bracket counts as missing, as in TeX.
GL = re.compile(r"\\gl\s*(?:\[([^\]]*)\])?\s*\{([^}]*)\}")
ADR = re.compile(r"\\adr\s*\{([^}]*)\}")
# Exempt from the plain check: the file of a decision, and in an appendix the link of one
# decision to another. A chapter links with \adr, so that the page counts.
FILE = r"file=ADR-\d{3}-[\w.-]+"
EXEMPT_TEXT = re.compile(FILE)
EXEMPT_APPENDIX = re.compile(FILE + r"|\\goto\{ADR-(\d{3})\}\[adr:\1\]")
# A plain reference, also with a tie, white space, dashes, a thin space, or two digits.
PLAIN = re.compile(r"ADR(?:\s+|~|-{1,3}|[\u2013\u2014]|\\,)?\d{2,3}\b")

findings = []


def key_of(term):
    """The key of a term of GLOSSARY.md: lower case, hyphens for everything else."""
    return re.sub(r"[^a-z0-9]+", "-", term.lower()).strip("-")


def prose(text):
    """The text without comments, verbatim blocks, and \\type{...}, line numbers kept.

    Comments go first, so that a comment naming \\starttyping does not open a block.
    """
    def blank(m):
        return "\n" * m.group(0).count("\n")

    text = re.sub(r"(?<!\\)%.*", "", text)
    text = re.sub(r"\\starttyping.*?\\stoptyping", blank, text, flags=re.S)
    # The argument of \type: braces nested one level deep, or <<...>>.
    return re.sub(r"\\type\s*(?:\{(?:[^{}]|\{[^{}]*\})*\}|<<.*?>>)", blank, text, flags=re.S)


def line_of(text, match):
    return text.count("\n", 0, match.start()) + 1


def plain_adrs(path, text, exempt):
    """Report every plain ADR reference of a prose text."""
    for m in PLAIN.finditer(exempt.sub(lambda e: " " * len(e.group(0)), text)):
        number = re.search(r"\d+", m.group(0)).group(0).zfill(3)
        findings.append(f"{path}:{line_of(text, m)}: plain {m.group(0)}, use \\adr{{{number}}}")


# Decisions: one entry per file in adr/.
adr_files = {p.name[4:7]: p.name for p in (ROOT / "adr").glob("ADR-[0-9][0-9][0-9]-*.md")}
decisions = {}
# The options may hold braced groups, two levels deep, with a bracket: title={\type{a} [b]}.
OPTIONS = re.compile(r"\\decision\[((?:[^]{}]|\{(?:[^{}]|\{[^{}]*\})*\})*)\]")
for m in OPTIONS.finditer(DECISIONS.read_text(encoding="utf-8")):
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

# Glossary: every key is declared once, is a term of GLOSSARY.md, and carries its German term.
glossary_md = GLOSSARY_MD.read_text(encoding="utf-8")
# A term of GLOSSARY.md: its bold name and its definition, up to the line _Avoid_, a blank line,
# a heading, or the end of the file. The German term is the parenthesis that ends the definition.
# The name stays on its line; only the definition may span lines.
TERM = re.compile(r"^\*\*([^*\n]+?)\*\*:((?s:.*?))(?=^_Avoid_|^\s*$|^#|\Z)", re.M)
GERMAN = re.compile(r"\(([^()]*)\)\s*$")
terms = {}
for m in TERM.finditer(glossary_md):
    german = GERMAN.search(m.group(2))
    terms[key_of(m.group(1))] = " ".join(german.group(1).split()) if german else None


def german_terms(named):
    """The spellings that an entry may use for a German term named in GLOSSARY.md."""
    whole = named.casefold()
    return {whole} | {part.strip() for part in whole.split(",")}


entries = set()
# Every entry is found by its key; one whose term does not follow as a braced argument is reported
# rather than skipped.
ENTRY = re.compile(r"\\glossaryentry\s*\{([^}]*)\}(?:\s*\{([^{}]*)\})?")
glossary_tex = re.sub(r"(?<!\\)%.*", "", GLOSSARY_TEX.read_text(encoding="utf-8"))
for key, german in ENTRY.findall(glossary_tex):
    german = " ".join(german.split())
    if not german:
        findings.append(f"{GLOSSARY_TEX}: the entry {key} has no German term as its argument")
    if key in entries:
        findings.append(f"{GLOSSARY_TEX}: a second entry for {key}")
    if key not in terms:
        findings.append(f"{GLOSSARY_TEX}: the key {key} is no term of GLOSSARY.md")
    elif terms[key] is None:
        findings.append(f"{GLOSSARY_MD}: the term of {key} names no German term in parentheses")
    elif german and german.casefold() not in german_terms(terms[key]):
        findings.append(
            f"{GLOSSARY_TEX}: the entry {key} is {german}, GLOSSARY.md names ({terms[key]})"
        )
    entries.add(key)

# No decision of the hub: neither the macro nor the plain name, in any file under docs/.
# The name stands alone: GitHub ADR is no decision of the hub.
HUB = re.compile(r"\\hubadr|\bHUB(?:\s+|~|-{1,3}|[\u2013\u2014]|\\,)?ADR", re.I)
SOURCES = [p for p in sorted(DOCS.rglob("*")) if p.suffix in {".tex", ".md", ".bib", ".svg"}]
for source in SOURCES + [GLOSSARY_MD]:
    try:
        text = source.read_text(encoding="utf-8")
    except UnicodeDecodeError as error:
        findings.append(f"{source}: not UTF-8 ({error.reason}), so it cannot be checked")
        continue
    for m in HUB.finditer(text):
        findings.append(f"{source}:{line_of(text, m)}: {m.group(0)}, a decision of the hub")

# The appendices: no use of a macro, no plain ADR.
for appendix in APPENDICES:
    text = prose(appendix.read_text(encoding="utf-8"))
    for m in list(GL.finditer(text)) + list(ADR.finditer(text)):
        findings.append(f"{appendix}:{line_of(text, m)}: {m.group(0)} in an appendix")
    plain_adrs(appendix, text, EXEMPT_APPENDIX)

# The uses in the text.
used_terms, used_adrs = set(), set()
for chapter in CHAPTERS:
    text = prose(chapter.read_text(encoding="utf-8"))
    for m in GL.finditer(text):
        key = m.group(1) or m.group(2)
        used_terms.add(key)
        if key not in entries:
            findings.append(f"{chapter}:{line_of(text, m)}: \\gl names no entry: {key}")
    for m in ADR.finditer(text):
        used_adrs.add(m.group(1))
        if m.group(1) not in decisions:
            findings.append(f"{chapter}:{line_of(text, m)}: \\adr names no decision: {m.group(1)}")
    plain_adrs(chapter, text, EXEMPT_TEXT)

for key in sorted(entries - used_terms):
    findings.append(f"{GLOSSARY_TEX}: the entry {key} is not used in any chapter")
for number in sorted(set(decisions) - used_adrs):
    findings.append(f"{DECISIONS}: ADR-{number} is not referenced in any chapter")

for finding in findings:
    print(finding)
sys.exit(1 if findings else 0)
