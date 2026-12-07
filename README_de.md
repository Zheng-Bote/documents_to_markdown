# documents_to_md

[English](README.md) | **Deutsch**

Ein schnelles, hardware-adaptives Rust CLI-Programm für **macOS** und **Linux**, das Dokumente verschiedenster Formate mithilfe von [`anydoc`](https://github.com/firecrawl/anydoc), [`pdf-inspector`](https://github.com/firecrawl/pdf-inspector) und **PP-OCRv6** (`oar-ocr` / ONNX Runtime + SIMD) lokal in sauberes **GitHub-Flavored Markdown** konvertiert.

## Features

- **Einzeldatei- oder Ordner-Konvertierung:** Verarbeitet eine einzelne Datei oder einen gesamten Ordner (optional rekursiv mit `-r`).
- **Intelligente Format-Priorisierung:** Liegt ein Dokument im selben Quell-Ordner in mehreren Formaten vor (z. B. `Local_AI_Search_Engine.epub` und `Local_AI_Search_Engine.pdf`), wird automatisch das strukturell beste Format (`.epub`) ausgewählt und das redundante Format übersprungen.
- **Hybride PDF-Extraktion & selektives PP-OCRv6 (`pdf-inspector` + `PP-OCRv6`):**
  - PDF-Seiten mit nativem Text werden direkt in Millisekunden extrahiert.
  - Nur Seiten, die tatsächlich OCR benötigen (z. B. `page 1 of 217 needs OCR` bei einem Buch-Cover oder gescannte Seiten), werden gerendert und über das **PP-OCRv6** ONNX-Modell erkannt und nahtlos mit den nativen Seiten zusammengeführt.
- **Multi-Backend PDF-Renderer (Zero-Config auf macOS & Linux):**
  1. `PDFium` (falls `libpdfium.dylib` / `libpdfium.so` vorhanden ist)
  2. **macOS Native `CoreGraphics` / `Quartz2D`** (`CGPDFDocument` + `CGBitmapContext` + **ARM64 NEON SIMD** RGBA→RGB-Konvertierung – funktioniert auf jedem Mac sofort ohne Zusatz-Bibliotheken!)
  3. **Pure-Rust `lopdf` XObject-Extractor** (extrahiert eingebettete Rasterbilder direkt in Rust)
- **Automatisches Obsidian-YAML-Frontmatter & eigene Templates:** Erzeugt standardmäßig für jede konvertierte Markdown-Datei ein strukturiertes YAML-Frontmatter (nach [`templates/entity.md`](templates/entity.md)) inkl. konfigurierbarem `source`-Link (`relative`, `wikilink`, `file-uri`, `absolute`), Zielordner als `notebook`, `creation date`, Templater-`modification date`, sicherer Re-Konvertierung (`--preserve-frontmatter`) sowie Offline-Extraktion von `description` und bis zu 5 Inhalts-/Bigramm-`tags` (optional mit lokaler Ollama-Anreicherung via `--ollama-model`). Abschaltbar über `--no-frontmatter`.
- **Persistente TOML-Konfiguration & native macOS-App:** Unterstützt `~/.config/documents_to_md/config.toml` und `./.documents_to_md.toml` (`--config` / `--no-config`) sowie eine eigenständige macOS-App `DocumentsToMd.app` (mit Retina-Icon, interaktiven Finder-Dialogen und Drag-and-Drop-`.dmg`).
- **Hardware-Adaptive Optimierung & SIMD:**
  Erkennt beim Start automatisch CPU-Architektur, Kernanzahl, **SIMD-Befehlssatz** (`ARM64 NEON`, `x86_64 AVX-512`, `AVX2+FMA`, `SSE4.1`), System-RAM sowie GPU/VRAM und passt Worker-Parallelität, ONNX Execution Provider (`CoreML`, `CUDA`, `OpenVINO`, `Level-3 SIMD CPU`), Batch-Größen und Render-DPI automatisch an.

---

## Architecture

![System Context](docs/architecture/00-system-context.svg)

---

## Hardware-Adaptive Profile & SIMD-Optimierung

Mit `--hw-info` lässt sich die erkannte Hardware und der berechnete Ausführungsplan anzeigen. Über `--hw-profile <PROFIL>` kann zudem jedes Referenz-Profil gezielt ausgewählt oder simuliert werden:

| Hardware-Profil (`--hw-profile`) | Erkannte Architektur & SIMD | ONNX Execution Provider | PP-OCRv6 Tuning (Worker / Threads / Batch / DPI) |
| :--- | :--- | :--- | :--- |
| **`intel-6c-64g-8vram`**<br>*(z. B. Intel CPU 6 Cores, 64GB RAM, 8GB VRAM)* | `x86_64 AVX2 + FMA` oder `AVX-512` | **NVIDIA CUDA** (VRAM-Arena auf 6 GB begrenzt, `ConvAlgo::Default`) + SIMD-CPU Fallback | **2 Worker × 3 Intra-Threads** (6 Kerne ausgelastet), 16 Seiten Batch-Chunk, 150 DPI, 2560px-Detektor Preload aktiv |
| **`mac-m1-32g`**<br>*(z. B. Mac Studio M1, 10 Cores, 32GB RAM)* | `ARM64 NEON (128-bit ASIMD)` | **Apple CoreML** (`MLProgram`, CPU + GPU + 16-Core Neural Engine, FP16) + NEON SIMD | **3 Worker × 3 Intra-Threads** (1 Kern frei für Quartz2D-Rendering), 12 Seiten Batch-Chunk, 150 DPI, 2560px-Detektor Preload aktiv |
| **`mac-m5-max-64g`**<br>*(z. B. Mac Studio M5 Max, 16 Cores, 64GB RAM)* | `ARM64 NEON (128-bit ASIMD)` | **Apple CoreML** (`MLProgram`, CPU + 40-Core GPU + Neural Engine, FP16) + NEON SIMD | **5 Worker × 3 Intra-Threads**, 24 Seiten Batch-Chunk, **180 DPI** High-Res Rendering, 2560px-Detektor Preload aktiv |
| **`cpu-simd`** | `NEON` / `AVX-512` / `AVX2` / `SSE4.1` | **ONNX Runtime Level-3 Native SIMD CPU** | 1–4 Worker (abhängig von Kernanzahl & RAM), SIMD-Ink-Density Vorfilter |

### Eingesetzte SIMD-Optimierungen
1. **Pixel-Konvertierung (`rgba_to_rgb_simd`):** Nutzt auf Apple Silicon / ARM64 native `vld4q_u8`- und `vst3q_u8`-NEON-Intrinsics (16 Pixel = 64 Bytes pro Takt de-interleaved) und auf `x86_64` `_mm_shuffle_epi8` (SSSE3/AVX2).
2. **SIMD Ink-Density Pre-Filter (`has_meaningful_foreground_ink_simd`):** Prüft gerenderte Seiten per Vektor-Vergleich (`vcpltq_u8` + `vaddvq_u8`) in `< 0.1 ms` auf Vordergrund-Tinte und überspringt leere Seiten ohne teure Neuronalnetz-Inferenz.
3. **PP-OCRv6 Tensor-Normalisierung (`oar-ocr` `simd`):** Nutzt `multiversion` + `wide` SIMD für Bild-Resizing und Tensor-Vorverarbeitung.

---

## Format-Priorisierung

Wenn im selben Ordner mehrere Dateien denselben Basisnamen (`file_stem`) besitzen, wählt `documents_to_md` das Format mit der höchsten semantischen Strukturqualität:

| Stufe | Kategorie | Dateiformate (absteigend nach Priorität) | Begründung |
| :--- | :--- | :--- | :--- |
| **1 (Beste)** | Moderne XML- & Open-Standards | `docx`, `docm`, `odt`, `epub`, `xlsx`, `xlsm`, `ods`, `pptx`, `pptm`, `ppsx`, `ppsm`, `odp` | Volle semantische Struktur (Überschriften, Tabellen, Listen, Links, Metadaten) |
| **2** | Binäre / Legacy Office-Formate | `xlsb`, `doc`, `xls`, `ppt`, `pps`, `pot` | Strukturierte Binärcontainer (OLE / BIFF) |
| **3** | Einfache Text-/Markup-Formate | `rtf`, `csv` | Eingeschränkte Struktur- bzw. Formatierungsmetadaten |
| **4 (Niedrigste)** | Fixes Seitenlayout | `pdf` | Hybrid-Verarbeitung über `pdf-inspector` + `PP-OCRv6` |

---

## Obsidian-YAML-Frontmatter & Templates

Standardmäßig beginnt jede konvertierte Markdown-Datei mit einem strukturierten YAML-Frontmatter auf Basis der mitgelieferten Standard-Vorlage [`templates/entity.md`](templates/entity.md):

```yaml
---
type: Reference
title: "Local AI Search Engine"
description: "A practical guide to indexing, embedding and searching documents with open-source AI."
status: ""
notebook: "data"
tags: [search-engine, local-ai, document, embedding-model, vector-database]
uses: []
depends_on: []
contains: []
references: []
adr: []
relation: []
source: "data/Local_AI_Search_Engine.epub"
api: ""
creation date: 2026-12-01 14:25
modification date: <% tp.file.last_modified_date("YYYY-MM-DD HH:mm:ss") %>
---
```

- **Titelerkennung:** `title` stammt aus dem eingebetteten Metadaten-Titel (`dc:title`, PDF `/Title`), sofern plausibel, sonst aus der ersten aussagekräftigen `# H1`-Überschrift (Inhalt, Copyright, Vorwort usw. werden übersprungen) und zuletzt aus dem Dateinamen. Templater `<% tp.file.title %>` liefert weiterhin den Dateinamen; `fill-empty` ersetzt Titel, die nur den Dateinamen wiederholen.
- **Offline-Metadaten & Heuristiken:** Liest eingebettete Dokument-Metadaten aus PDF (`/Info`), OOXML (`docProps/core.xml`), ODF (`meta.xml`) und EPUB (`.opf`) und nutzt als Fallback Pure-Rust-Heuristiken (inkl. PDF-De-Hyphenation, DE/EN-Vorspann-Filterung und gewichteter Überschriften-/Titel-Bigramm-Tag-Extraktion).
- **Sichere Re-Konvertierung (`--preserve-frontmatter`):** Behält manuell gepflegtes YAML-Frontmatter unverändert bei und aktualisiert nur den Markdown-Inhalt darunter.
- **Direktes Frontmatter-Update (`--update-frontmatter <missing|fill-empty>`):** Ergänzt fehlendes Frontmatter (`missing`) oder füllt fehlende Schema-Keys und leere Felder (`fill-empty`) direkt in bestehenden `.md`-Dateien (Einzeldatei oder rekursiver Ordner) nach – ganz ohne Neu-Konvertierung von PDF/Office. Verknüpft automatisch passende Originaldateien im selben Ordner oder via `--source-dir <ORDNER>` nach Format-Priorität.
- **Flexibles `source`-Format (`--source-format`):** Wahl zwischen `relative` (Standard), `wikilink` (optional Vault-relativ über `--vault-root`), RFC-3986-kodierter `file-uri` oder `absolute`.
- **Eigene Templates (`--frontmatter-template` / `DOCUMENTS_TO_MD_TEMPLATE`):** [`templates/entity.md`](templates/entity.md) kopieren und beliebig um eigene Properties erweitern; Kommentare sowie Template-Body unterhalb von `---` werden automatisch entfernt.
- **Persistente TOML-Konfiguration (`--config` / `--no-config`):** Wiederkehrende Standardwerte lassen sich in `~/.config/documents_to_md/config.toml` (benutzerweit) und/oder `./.documents_to_md.toml` (projektlokal) ablegen. Priorität: `CLI-Flags > Umgebungsvariablen > lokale Config > User-Config > Standardwerte`:
  ```toml
  recursive = true

  [frontmatter]
  preserve_frontmatter = true
  source_format = "wikilink"
  vault_root = "~/Documents/obsidian-vault"
  template = "templates/entity.md"
  max_tags = 5

  [ocr]
  mode = "auto"
  offline = false

  [hardware]
  profile = "auto"

  [ollama]
  # Optionale lokale KI-Anreicherung (weglassen für 100 % Offline-Heuristik)
  # model = "qwen2.5:7b"
  # url = "http://127.0.0.1:11434"
  # timeout = 30
  ```
- **Optionale lokale Ollama-Anreicherung (`--ollama-model`):** Strikt opt-in (Standard erzeugt keinerlei Netzwerkzugriffe). Sendet einen begrenzten Auszug (Titel, Überschriften, Einleitungstext) per strukturiertem JSON-Schema an dein lokales Ollama (`--ollama-url` / `OLLAMA_HOST`, Standard `http://127.0.0.1:11434`) für semantische 1-Satz-`description` und Inhalts-`tags` – mit automatischem Fallback auf die Offline-Heuristik, falls Ollama nicht erreichbar ist.

---

## Installation & Build

```bash
# Optional auf macOS für lokales PP-OCRv6 (falls noch nicht installiert):
brew install onnxruntime

# Release-Binary mit nativer CPU-SIMD-Optimierung kompilieren:
RUSTFLAGS="-C target-cpu=native" cargo build --release

# Oder über das Makefile bauen (Release-Binary + macOS .app-Bundle + Drag-and-Drop .dmg):
make build
make macos-app
make macos-dmg

# CLI-Binary (~/.local/bin) und macOS-App (~/Applications) ohne sudo installieren:
make install
```

Unter macOS bietet `DocumentsToMd.app` ein eigenes App-Icon sowie einen interaktiven Finder-Dialog mit Auswahl von Einzeldatei oder Ordner, Konvertierungsmodus (`--skip-existing` vs. `--preserve-frontmatter`) und optionalem rekursivem Scan (`-r`). Drag-and-Drop und direkte CLI-Argumente werden weiterhin unverändert durchgereicht.

---

## Verwendung

```text
Usage: documents_to_md [OPTIONS] [EINGABE]

Arguments:
  [EINGABE]  Eingabedatei oder Quell-Ordner (optional bei `--hw-info`)

Options:
  -o, --output <AUSGABE>     Optionale Zieldatei (bei Einzeldatei) oder Ziel-Ordner (bei Ordner-Konvertierung)
  -r, --recursive            Ordner rekursiv inklusive aller Unterverzeichnisse durchsuchen
      --stdout               Markdown direkt auf der Standardausgabe (stdout) ausgeben (nur für Einzeldateien)
      --skip-existing        Konvertierung überspringen, falls die `.md`-Zieldatei bereits existiert
      --dry-run              Trockenlauf: Zeigt an, welche Dateien konvertiert und welche Formate übersprungen würden
      --ocr <MODUS>          OCR-Modus für PDF-Dateien via pdf-inspector + PP-OCRv6 [default: auto] [possible values: auto, force, off]
      --ocr-dpi <DPI>        Optionale Render-Auflösung in DPI für PDF-OCR-Seiten (Standard: hardwareabhängig 150 oder 180 DPI)
      --ocr-offline          Keine fehlenden PP-OCRv6 ONNX-Modelle aus dem Internet herunterladen
      --hw-profile <PROFIL>  Hardware-Profil für SIMD / Threading / GPU-Optimierung [default: auto]
                             [possible values: auto, intel-6c-64g-8vram, mac-m1-32g, mac-m5-max-64g, cpu-simd]
      --hw-info              Erkannte Computer-Hardware (CPU, SIMD, RAM, GPU/VRAM) und Optimierungsparameter anzeigen
      --config <PFAD>        Pfad zu einer expliziten TOML-Konfigurationsdatei (überschreibt automatisch erkannte Config-Dateien)
      --no-config            Automatisch erkannte TOML-Konfigurationsdateien ignorieren
      --no-frontmatter       Automatische YAML-Frontmatter-Erzeugung deaktivieren (standardmäßig aktiv)
      --preserve-frontmatter Bestehendes YAML-Frontmatter beim Überschreiben vorhandener `.md`-Dateien erhalten (aktualisiert nur den Inhalt)
      --update-frontmatter <MODUS>
                             Fehlendes Frontmatter (`missing`) oder fehlende/leere Felder (`fill-empty`) direkt in `.md`-Dateien ergänzen
      --source-dir <ORDNER>  Optionaler Ordner mit Originaldateien zur `source`-Verknüpfung bei `--update-frontmatter`
      --type <TYPE>          Feld `type` im YAML-Frontmatter [Standard: Reference]
      --notebook <NAME>      Feld `notebook` im YAML-Frontmatter überschreiben (Standard: Name des Zielordners)
      --status <STATUS>      Optionales Feld `status` im YAML-Frontmatter
      --description <TEXT>   Automatisch extrahierte `description` im YAML-Frontmatter überschreiben
      --tag <TAG>            Zusätzliche(n) Tag(s) für das YAML-Frontmatter (mehrfach nutzbar)
      --max-tags <ANZAHL>    Maximale Anzahl automatisch extrahierter Inhalts-Tags [Standard: 5]
      --source-format <FMT>  Format des `source`-Links im YAML-Frontmatter [Standard: relative]
                             [mögliche Werte: relative, wikilink, file-uri, absolute]
      --vault-root <ORDNER>  Optionales Obsidian-Vault-Stammverzeichnis (für Vault-relative `--source-format wikilink`-Links)
      --frontmatter-template <PFAD>
                             Pfad zu einer externen Obsidian-/Templater-Frontmatter-Vorlage (auch via `DOCUMENTS_TO_MD_TEMPLATE`)
      --ollama-model <MODEL> Opt-in lokales Ollama-Modell für semantische `description` & `tags` (Standard: aus / offline)
      --ollama-url <URL>     Basis-URL für lokale Ollama-API [Standard: `OLLAMA_HOST` oder `http://127.0.0.1:11434`]
      --ollama-timeout <SEK> HTTP-Timeout in Sekunden für Ollama-Anfragen [Standard: 30]
  -v, --verbose              Ausführliche Ausgabe (listet u.a. ignorierte schlechtere Formate, Hardware-Profil und OCR-Statistiken auf)
  -h, --help                 Hilfe anzeigen (Kurzübersicht mit `-h`, ausführliche Hilfe mit `--help`)
  -V, --version              Programm-, anydoc- und pdf-inspector-Version anzeigen
```

### Beispiele

```bash
# 1. Erkannte Hardware & SIMD-Konfiguration anzeigen
./target/release/documents_to_md --hw-info

# 2. Ordner konvertieren (inkl. Hybrid-OCR für PDFs wie The_Ollama_Assistant_Handbook.pdf)
./target/release/documents_to_md data --skip-existing -o data/md/ -v

# 3. Bestimmtes Hardware-Profil testen/erzwingen
./target/release/documents_to_md data -o data/md/ --hw-profile mac-m5-max-64g -v

# 4. Aktualisiertes Dokument neu konvertieren und gepflegtes Frontmatter erhalten
./target/release/documents_to_md handbook.pdf --preserve-frontmatter

# 5. Mit Obsidian-Wikilinks und eigener Frontmatter-Vorlage konvertieren
./target/release/documents_to_md ./vault/docs -r \
  --source-format wikilink --vault-root ./vault \
  --frontmatter-template templates/entity.md

# 6. Konvertierung ohne YAML-Frontmatter
./target/release/documents_to_md report.docx --no-frontmatter

# 7. Mit expliziter TOML-Konfigurationsdatei konvertieren
./target/release/documents_to_md ./vault/docs --config ~/.config/documents_to_md/config.toml

# 8. Description & Tags optional per lokalem Ollama-Modell anreichern (Opt-in)
./target/release/documents_to_md handbook.pdf --ollama-model qwen2.5:7b

# 9. Fehlendes oder leeres Frontmatter direkt in bestehenden .md-Dateien nachpflegen
./target/release/documents_to_md ./vault/notes -r --update-frontmatter fill-empty --source-dir ./originals --dry-run

# 10. Vollständig über Umgebungsvariablen ausführen (ohne CLI-Flags)
DOCUMENTS_TO_MD_INPUT=./vault/docs DOCUMENTS_TO_MD_RECURSIVE=true \
  DOCUMENTS_TO_MD_SOURCE_FORMAT=wikilink DOCUMENTS_TO_MD_VAULT_ROOT=./vault \
  ./target/release/documents_to_md
```

### Umgebungsvariablen

Jeder CLI-Parameter kann auch über Umgebungsvariablen gesetzt werden (Priorität: **`CLI > ENV > lokale .documents_to_md.toml > User-config.toml > Standardwerte`**). Boolesche Variablen akzeptieren `true`/`false`, `1`/`0`, `yes`/`no`, `on`/`off`; leere Zeichenketten gelten als nicht gesetzt.

| CLI-Parameter | Umgebungsvariable | Alias / Hinweise |
| :--- | :--- | :--- |
| `[EINGABE]` | `DOCUMENTS_TO_MD_INPUT` | Eingabedatei oder Quell-Ordner |
| `-o, --output` | `DOCUMENTS_TO_MD_OUTPUT` | Unterstützt `~/`-Expansion |
| `-r, --recursive` | `DOCUMENTS_TO_MD_RECURSIVE` | Boolean |
| `--stdout` | `DOCUMENTS_TO_MD_STDOUT` | Boolean |
| `--skip-existing` | `DOCUMENTS_TO_MD_SKIP_EXISTING` | Boolean |
| `--dry-run` | `DOCUMENTS_TO_MD_DRY_RUN` | Boolean |
| `--ocr` | `DOCUMENTS_TO_MD_OCR` | `auto`, `force`, `off` |
| `--ocr-dpi` | `DOCUMENTS_TO_MD_OCR_DPI` | Positive Zahl (z. B. `150`, `180`) |
| `--ocr-offline` | `DOCUMENTS_TO_MD_OCR_OFFLINE` | Boolean |
| `--hw-profile` | `DOCUMENTS_TO_MD_HW_PROFILE` | `auto`, `intel-6c-64g-8vram`, `mac-m1-32g`, `mac-m5-max-64g`, `cpu-simd` |
| `--hw-info` | `DOCUMENTS_TO_MD_HW_INFO` | Boolean |
| `--config` | `DOCUMENTS_TO_MD_CONFIG` | Expliziter TOML-Konfigurationspfad |
| `--no-config` | `DOCUMENTS_TO_MD_NO_CONFIG` | Boolean |
| `--no-frontmatter` | `DOCUMENTS_TO_MD_NO_FRONTMATTER` | Boolean |
| `--preserve-frontmatter` | `DOCUMENTS_TO_MD_PRESERVE_FRONTMATTER` | Boolean |
| `--update-frontmatter` | `DOCUMENTS_TO_MD_UPDATE_FRONTMATTER` | `missing`, `fill-empty` |
| `--source-dir` | `DOCUMENTS_TO_MD_SOURCE_DIR` | Ordner mit Originaldateien |
| `--type` | `DOCUMENTS_TO_MD_TYPE` | Notiz-Typ (z. B. `Reference`, `Note`, `ADR`) |
| `--notebook` | `DOCUMENTS_TO_MD_NOTEBOOK` | Notebook-Name |
| `--status` | `DOCUMENTS_TO_MD_STATUS` | Status-Text |
| `--description` | `DOCUMENTS_TO_MD_DESCRIPTION` | Eigene Beschreibung |
| `--tag` | `DOCUMENTS_TO_MD_TAGS` | Alias: `DOCUMENTS_TO_MD_TAG` (`,`- oder `;`-getrennt) |
| `--max-tags` | `DOCUMENTS_TO_MD_MAX_TAGS` | Ganzzahl (`>= 0`) |
| `--source-format` | `DOCUMENTS_TO_MD_SOURCE_FORMAT` | `relative`, `wikilink`, `file-uri`, `absolute` |
| `--vault-root` | `DOCUMENTS_TO_MD_VAULT_ROOT` | Obsidian-Vault-Stammverzeichnis |
| `--frontmatter-template` | `DOCUMENTS_TO_MD_FRONTMATTER_TEMPLATE` | Alias: `DOCUMENTS_TO_MD_TEMPLATE` |
| `--ollama-model` | `DOCUMENTS_TO_MD_OLLAMA_MODEL` | Opt-in Ollama-Modellname |
| `--ollama-url` | `DOCUMENTS_TO_MD_OLLAMA_URL` | Fallback: `OLLAMA_HOST` |
| `--ollama-timeout` | `DOCUMENTS_TO_MD_OLLAMA_TIMEOUT` | Sekunden (`>= 1`) |
| `-v, --verbose` | `DOCUMENTS_TO_MD_VERBOSE` | Boolean |

---

## Architektur

Die Architektur-Dokumentation mit D2-Diagrammen (Systemkontext, Modulkarte, Konvertierungs- und PDF/OCR-Pipelines, hardware-adaptiver Plan, Frontmatter, Konfigurationsvorrang und Build-/Laufzeit-Topologie) liegt unter [`docs/architecture`](docs/architecture/README.md). Alle SVGs lassen sich mit `docs/architecture/render.sh` neu erzeugen.
