# Structurizr C4-Modell

Dieser Ordner enthält das **Structurizr-DSL-Modell** für `documents_to_md` sowie
zwei daraus exportierte C4-Ansichten:

- **System Context** – das System im Zentrum, seine Nutzer und direkten
  Laufzeitabhängigkeiten.
- **System Landscape** – das erweiterte Ökosystem inklusive Maintainer,
  CI/CD und dem Obsidian-Vault.

Beide Diagramme werden als **SVG** exportiert. Die zugehörigen
**Legenden** (`*-key.svg`) werden von Structurizr automatisch aus den
verwendeten Element- und Beziehungstypen erzeugt.

## Dateien

| Datei | Inhalt |
| :--- | :--- |
| [`workspace.dsl`](workspace.dsl) | Structurizr-DSL-Modell, Views und Styles (maßgebliche Quelle) |
| [`SystemContext.svg`](SystemContext.svg) | C4 Level 1 – System Context |
| [`SystemContext-key.svg`](SystemContext-key.svg) | Automatische Legende zum System Context |
| [`SystemLandscape.svg`](SystemLandscape.svg) | C4 System Landscape |
| [`SystemLandscape-key.svg`](SystemLandscape-key.svg) | Automatische Legende zur System Landscape |
| [`render.sh`](render.sh) | Validiert das Modell und exportiert alle SVGs neu |

**Stand:** 2026-12-06 · Basis-Commit `bc67b02`

## System Context

![System Context](SystemContext.svg)

### Legende

![Legende System Context](SystemContext-key.svg)

Der System Context zeigt:

- **Akteure:** CLI-Nutzer:innen (Terminal, Skripte, CI) und macOS-Nutzer:innen
  (Finder, Drag & Drop über `DocumentsToMd.app`).
- **System in Scope:** `documents_to_md` als lokales CLI zur Konvertierung in
  GitHub-Flavored Markdown.
- **Direkte Laufzeitabhängigkeiten:**
  - `anydoc` für strukturierte Dokumentformate,
  - `pdf-inspector` für native PDF-Extraktion und OCR-Routing,
  - `ONNX Runtime + PP-OCRv6` für die OCR-Inferenz,
  - `OS-PDF-Stack` für die Seitenrasterung,
  - `Ollama` optional für die Frontmatter-Anreicherung,
  - das lokale Dateisystem für Quellen und Markdown-Ziele,
  - der PP-OCRv6 Model Host für den einmaligen Modelldownload.
- **Nicht im Context enthalten:** CI/CD und Maintainer:in. Beide sind
  Build-Zeit-Akteure und erscheinen deshalb nur in der System Landscape.

## System Landscape

![System Landscape](SystemLandscape.svg)

### Legende

![Legende System Landscape](SystemLandscape-key.svg)

Die System Landscape zeigt das größere Ökosystem:

- Maintainer:innen entwickeln, testen und veröffentlichen Releases.
- CI/CD (GitHub Actions) baut, testet und paketiert die Artefakte.
- Der Obsidian-Vault konsumiert die erzeugten Markdown-Dateien und das
  YAML-Frontmatter.
- Alle Laufzeitabhängigkeiten und Akteure des System Context sind ebenfalls
  enthalten.

Damit beantwortet die Landscape die Frage „Welche Systeme und Rollen gehören
zum Produktumfeld?“, während der Context auf die direkten Beziehungen von
`documents_to_md` fokussiert.

## Modellierungsentscheidungen

1. **Ein Modell, zwei Sichten.** Beide Diagramme werden aus derselben
   `workspace.dsl` erzeugt. Änderungen am Modell wirken sich auf beide Views aus.
2. **Eingebettete Bibliotheken als externe Systeme.** `anydoc`,
   `pdf-inspector` und `ONNX Runtime` sind keine separaten Dienste, sondern
   eingebettete Bibliotheken. Sie werden hier trotzdem als externe Systeme
   dargestellt, weil sie architektonisch prägend sind. In einem strikten
   C4-Modell wären sie Container innerhalb von `documents_to_md`.
3. **Optionale Abhängigkeit.** Ollama und die zugehörige Beziehung sind mit
   `Optional` getaggt und erscheinen in der Legende bernsteinfarben bzw.
   gestrichelt.
4. **Context-Filter.** Der System Context blendet Elemente mit dem Tag `CI`
   explizit aus. Dadurch bleibt er auf Laufzeitbeziehungen fokussiert.
5. **Offline-fähige Styles.** Es wird kein externes Structurizr-Theme geladen.
   Farben, Formen und Beziehungsstile sind direkt in der DSL definiert, damit
   die SVGs ohne Netzwerkzugriff reproduzierbar bleiben.
6. **Keine Secrets.** Das Modell enthält keine Tokens, Zugangsdaten oder
   internen URLs mit Credentials.

## Bearbeiten und Rendern

Voraussetzung: `structurizr` ist installiert (z. B. via `brew install structurizr`).

```bash
cd docs/architecture/structurizr

# Modell validieren
structurizr validate -w workspace.dsl

# Beide Views als SVG inklusive Legenden exportieren
structurizr export -w workspace.dsl -f svg -o .

# Oder das Hilfsskript verwenden
./render.sh
```

Der SVG-Export nutzt den browserbasierten Structurizr-Renderer. Beim ersten
Lauf werden die benötigten Playwright-Browser heruntergeladen. Die Dateien
`SystemContext-key.svg` und `SystemLandscape-key.svg` werden automatisch
mitgeschrieben.

## Hinweise

- Die exportierten SVGs enthalten einen Export-Zeitstempel. Bei jedem
  erneuten Rendern ändert sich dieser Zeitstempel.
- Die Legenden sind eigenständige SVGs und werden im README direkt unter den
  jeweiligen Diagrammen eingebunden.
- Für eine interaktive Ansicht kann `structurizr local` im Ordner mit der
  `workspace.dsl` gestartet werden.
- Für eine strengere C4-Modellierung könnte später eine Container-View
  ergänzt werden, die die internen Module (`main.rs`, `config.rs`,
  `pdf_ocr.rs`, …) und die eingebetteten Bibliotheken als Container zeigt.
