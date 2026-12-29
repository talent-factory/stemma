# Stemma

Versionskontrollsystem in Rust. API-first, mit Git-artiger CLI, ohne Git-Repository-Kompatibilität.

**Status:** Phase 5 ist umgesetzt (Version 0.5.0): Netzwerk und Hub mit `remote`, `clone`, `fetch` und `push`, Pull Requests und Merge über einen Hub, Namensräume mit Sichtbarkeit (`namespace`, `account`, `activity`) und `purge --remote` und `purge --follow` für ein Geheimnis auf einem Hub (Kapitel 8 des Buchs). Dazu kommen Phase 4 mit Akteuren und Zusammenarbeit (Lease, Pull Request, Merge-Gate, Akteursregister; offen bleibt die Lease-Anbindung der übrigen schreibenden Befehle, Kapitel 7 des Buchs) und Phase 3 mit Branches, Merge, Rebase und einer zweiten Arbeitskopie. Es gibt die Befehle `init`, `track`, `commit`, `status`, `diff`, `log`, `tag`, `branch`, `switch`, `merge`, `rebase`, `worktree`, `lease`, `pr`, `check`, `register`, `enforce`, `remote`, `clone`, `fetch`, `push`, `activity`, `account`, `namespace`, `op log`, `op anchor`, `op restore` und `op verify`; `purge` entfernt ein Geheimnis aus Verlauf und Log und zeigt ohne `--apply` nur den Plan (ADR-014). Die Arbeitskopie ist ein Commit, und jeder Befehl, der sie ändert, nimmt einen Snapshot (ADR-010). Die Befehle stehen in der Referenz des Buchs (`docs/chapters/12-cli-reference.tex`).

**Ein Akteur pro Arbeitskopie.** Ein Snapshot trägt den Akteur des Befehls ein und speichert alles, was im Verzeichnis liegt. Deshalb arbeitet jeder Akteur, Mensch oder Agent, in einer eigenen Arbeitskopie. Zwei Akteure in einem Verzeichnis sind kein unterstützter Betrieb, und das Programm lehnt den Snapshot eines anderen Akteurs ab (ADR-010); ein zweiter Akteur bekommt mit `stemma worktree add` seine eigene Arbeitskopie.

## Der Name

*Stemma* (gr. στέμμα, Kranz) heisst in der Textkritik der Stammbaum der Handschriften. Woher der Name kommt und was er für das Projekt bedeutet, steht in der Einleitung des Buchs (`docs/chapters/01-introduction.tex`, Abschnitt «Der Name»).

## Aufbau

- `crates/stemma-core`: Kern (Objekte, Refs, Autorisierung). Alle Oberflächen rufen diesen Kern auf.
- `crates/stemma-api`: API-Schicht (ADR-034): Anfrage, Aufruf des Kerns und Ergebnis jedes Befehls, das JSON der Befehle mit `--json`, die Exit-Codes der Fehlschläge und die Anbindung von `stemma-remote`.
- `crates/stemma-cli`: Kommandozeile, Binary `stemma`. Sie ruft jeden Befehl über `stemma-api` auf.
- `crates/stemma-tui`: Oberfläche im Terminal für `stemma diff --tui` (ratatui).
- `crates/stemma-mcp`: MCP-Server, Binary `stemma-mcp` (ADR-035). Er bietet die Operationen einer Arbeitskopie über `stemma-api` einem Agenten als Werkzeuge an.
- `crates/stemma-remote`: HTTP-Client zum Hub (ureq mit rustls), der den `Transport` des Kerns umsetzt.
- `docs/`: Buch (ConTeXt), Quellen folgen.
- `adr/`: Architekturentscheidungen. Siehe `adr/README.md`.

Für Phase 6 ist ein MCP-Server (`stemma-mcp`) als eigene Crate vorgeschlagen, der die
API-Schicht als zweiter Aufrufer nutzt.

## Lizenz

Copyright (c) 2026 Talent Factory GmbH.

Stemma steht wahlweise unter der MIT-Lizenz (`LICENSE-MIT`) oder der Apache-Lizenz 2.0 (`LICENSE-APACHE`). Das gilt für den Kern, die Kommandozeile und das Buch in diesem Repository. Den Hub aus Phase 5 kann die Talent Factory GmbH zusätzlich als kostenpflichtigen Dienst anbieten. Wie Beiträge angenommen werden, steht in `CONTRIBUTING.md`.
