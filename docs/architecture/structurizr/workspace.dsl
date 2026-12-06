workspace "documents_to_md" "C4-Architektur von documents_to_md: System Context und System Landscape." {

    model {
        cliUser = person "CLI-Nutzer:in" "Startet Konvertierungen im Terminal, in Skripten oder in CI." {
            tags "Actor"
        }

        macUser = person "macOS-Nutzer:in" "Nutzt DocumentsToMd.app über Finder oder Drag & Drop." {
            tags "Actor"
        }

        maintainer = person "Maintainer:in" "Entwickelt, testet und veröffentlicht Releases." {
            tags "Actor"
        }

        documentsToMd = softwareSystem "documents_to_md" "Lokales CLI zur Konvertierung von Dokumenten in GitHub-Flavored Markdown mit hardware-adaptivem PP-OCRv6." {
            tags "System in Scope"
        }

        anydoc = softwareSystem "anydoc" "Eingebettete Rust-Bibliothek für DOCX, ODT, XLSX, PPTX, EPUB, RTF, CSV und PDF." {
            tags "External Library"
        }

        pdfInspector = softwareSystem "pdf-inspector" "Eingebettete Rust-Bibliothek für native PDF-Textextraktion, OCR-Routing und Seiten-Fusion." {
            tags "External Library"
        }

        onnxRuntime = softwareSystem "ONNX Runtime + PP-OCRv6" "OCR-Inferenz mit PP-OCRv6 Small über CoreML, CUDA, OpenVINO oder SIMD-CPU." {
            tags "External Library"
        }

        osPdfStack = softwareSystem "OS-PDF-Stack" "PDFium, macOS CoreGraphics/Quartz2D oder Pure-Rust-lopdf zur Seitenrasterung." {
            tags "External System"
        }

        ollama = softwareSystem "Ollama" "Optionale lokale LLM-Anreicherung für Beschreibung und Tags." {
            tags "External System,Optional"
        }

        filesystem = softwareSystem "Lokales Dateisystem" "Quelldokumente, Markdown-Ziele und Obsidian-Vault." {
            tags "External System,Storage"
        }

        obsidian = softwareSystem "Obsidian Vault" "Konsumiert die erzeugten Markdown-Dateien und das YAML-Frontmatter." {
            tags "External System"
        }

        modelHost = softwareSystem "PP-OCRv6 Model Host" "HTTP-Quelle für den einmaligen Download der PP-OCRv6-Small-Modelle." {
            tags "External System"
        }

        ci = softwareSystem "CI/CD (GitHub Actions)" "Baut, testet und paketiert Releases für macOS und Linux." {
            tags "CI"
        }

        cliUser -> documentsToMd "Konvertiert Dateien" "CLI"
        macUser -> documentsToMd "Konvertiert per Drag & Drop" "App/Finder"

        documentsToMd -> anydoc "Konvertiert Office, EPUB und CSV" "In-Process"
        documentsToMd -> pdfInspector "Extrahiert PDF-Text und routet OCR-Seiten" "In-Process"
        documentsToMd -> onnxRuntime "Führt PP-OCRv6 aus" "ONNX"
        documentsToMd -> osPdfStack "Rastert PDF-Seiten" "PDFium/CoreGraphics/lopdf"
        documentsToMd -> ollama "Reichert Frontmatter an" "HTTP, opt-in" {
            tags "Optional"
        }
        documentsToMd -> filesystem "Liest Quellen und schreibt Markdown" "Dateisystem"
        documentsToMd -> modelHost "Lädt PP-OCRv6-Modelle" "HTTPS"

        filesystem -> obsidian "Stellt Markdown im Vault bereit" "Dateien"

        maintainer -> ci "Pusht Code und Tags" "Git"
        ci -> documentsToMd "Baut und testet" "cargo"
    }

    views {
        systemLandscape "SystemLandscape" "System Landscape – documents_to_md und sein Ökosystem" {
            include *
            autolayout tb
        }

        systemContext documentsToMd "SystemContext" "System Context – documents_to_md und seine direkten Abhängigkeiten" {
            include *
            exclude "element.tag==CI"
            autolayout tb
        }

        styles {
            element "Element" {
                background "#FFFFFF"
                color "#1F2937"
            }

            element "Person" {
                background "#08427B"
                color "#FFFFFF"
                shape Person
            }

            element "Software System" {
                background "#1168BD"
                color "#FFFFFF"
            }

            element "External System" {
                background "#8C8C8C"
                color "#FFFFFF"
            }

            element "External Library" {
                background "#5A6B7B"
                color "#FFFFFF"
            }

            element "Optional" {
                background "#B7791F"
                color "#FFFFFF"
            }

            element "CI" {
                background "#6B46C1"
                color "#FFFFFF"
            }

            relationship "Relationship" {
                color "#4B5563"
            }

            relationship "Optional" {
                color "#B7791F"
                dashed true
            }
        }
    }
}
