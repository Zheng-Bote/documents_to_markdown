# documents_to_md

Ein schnelles Rust CLI-Programm für **macOS** und **Linux** (sowie Windows), das Dokumente verschiedenster Formate mithilfe des [`anydoc`](https://github.com/firecrawl/anydoc)-Crates lokal in sauberes **GitHub-Flavored Markdown** konvertiert.

## Features

- **Einzeldatei- oder Ordner-Konvertierung:** Verarbeitet eine einzelne Datei oder einen gesamten Ordner.
- **Optional rekursiv (`-r` / `--recursive`):** Durchsucht auf Wunsch alle Unterverzeichnisse.
- **Intelligente Format-Priorisierung:** Liegt ein Dokument im selben Quell-Ordner in mehreren Formaten vor (z. B. `bericht.docx`, `bericht.doc`, `bericht.rtf` und `bericht.pdf`), wird automatisch das strukturell beste Format (`.docx`) ausgewählt und die redundanten Formate übersprungen.
- **Automatischer Fallback:** Sollte die Datei im bevorzugten Format beschädigt oder nicht lesbar sein (z. B. ein gescanntes PDF ohne Text oder eine defekte Datei), versucht das Tool automatisch das nächstbeste vorhandene Format derselben Datei.
- **Flexible Ausgabe:** Schreibt standardmäßig `<dateiname>.md` neben die Quelldatei, unterstützt aber auch ein separates Zielverzeichnis (`-o`) unter Beibehaltung der Ordnerstruktur oder die direkte Ausgabe auf `stdout` (`--stdout`).

---

## Format-Priorisierung

Wenn im selben Ordner mehrere Dateien denselben Basisnamen (`file_stem`) besitzen, wählt `documents_to_md` das Format mit der höchsten semantischen Strukturqualität:

| Stufe | Kategorie | Dateiformate (absteigend nach Priorität) | Begründung |
| :--- | :--- | :--- | :--- |
| **1 (Beste)** | Moderne XML- & Open-Standards | `docx`, `docm`, `odt`, `epub`, `xlsx`, `xlsm`, `ods`, `pptx`, `pptm`, `ppsx`, `ppsm`, `odp` | Volle semantische Struktur (Überschriften, Tabellen, Listen, Links, Metadaten) |
| **2** | Binäre / Legacy Office-Formate | `xlsb`, `doc`, `xls`, `ppt`, `pps`, `pot` | Strukturierte Binärcontainer (OLE / BIFF) |
| **3** | Einfache Text-/Markup-Formate | `rtf`, `csv` | Eingeschränkte Struktur- bzw. Formatierungsmetadaten |
| **4 (Niedrigste)** | Fixes Seitenlayout | `pdf` | Kein nativer Dokumentenbaum; erfordert Layout-Rekonstruktion |

---

## Installation & Build

```bash
# Release-Binary kompilieren
cargo build --release

# Binary liegt anschließend unter:
./target/release/documents_to_md
```

---

## Verwendung

```text
Usage: documents_to_md [OPTIONS] <EINGABE>

Arguments:
  <EINGABE>  Eingabedatei oder Quell-Ordner

Options:
  -o, --output <AUSGABE>  Optionale Zieldatei (bei Einzeldatei) oder Ziel-Ordner (bei Ordner-Konvertierung).
                          Standardmäßig wird `<dateiname>.md` direkt neben der Quelldatei erstellt
  -r, --recursive         Ordner rekursiv inklusive aller Unterverzeichnisse durchsuchen
      --stdout            Markdown direkt auf der Standardausgabe (stdout) ausgeben (nur für Einzeldateien)
      --skip-existing     Konvertierung überspringen, falls die `.md`-Zieldatei bereits existiert
      --dry-run           Trockenlauf: Zeigt an, welche Dateien konvertiert und welche Formate übersprungen würden, ohne Dateien zu schreiben
  -v, --verbose           Ausführliche Ausgabe (listet u.a. ignorierte schlechtere Formate auf)
  -h, --help              Hilfe anzeigen (Kurzübersicht mit `-h`, ausführliche Hilfe mit `--help`)
  -V, --version           Programm- und anydoc-Version anzeigen
```

### Beispiele

1. **Einzelne Datei konvertieren** (erzeugt `vertrag.md` im selben Ordner):
   ```bash
   documents_to_md /pfad/zu/vertrag.docx
   ```

2. **Einzelne Datei nach `stdout` konvertieren** (z. B. für Unix-Pipes):
   ```bash
   documents_to_md /pfad/zu/tabelle.xlsx --stdout
   ```

3. **Einen Ordner (nicht-rekursiv) konvertieren:**
   ```bash
   documents_to_md ./dokumente -v
   ```

4. **Einen Ordner rekursiv in ein separates Ausgabe-Verzeichnis konvertieren:**
   ```bash
   documents_to_md ./dokumente -r -o ./markdown_export -v
   ```

5. **Trockenlauf (`--dry-run`) zur Prüfung der Format-Auswahl:**
   ```bash
   documents_to_md ./dokumente -r --dry-run
   ```
