# Typst eingebettet – Quellstellen für den Agenten

Stand: 2026-12-21 (gehärtete Fassung, 2. Runde)

## Absicht und Warum

Heute ruft pdfnotator für `.typ`-Dokumente das externe Programm `typst watch` auf.
Der Agent bekommt zu jedem Kommentar Zitat, Seite und Screenshot und muss die
passende Stelle in der Quelle selbst suchen. Das kostet Zeit und Tokens und geht
oft schief: mehrere Dateien, Markup (`*fett*`, `#emph[…]`), Silbentrennung,
typografische Anführungszeichen und Formeln machen grep unzuverlässig, und
Flächen, Skizzen und Messungen haben gar keinen Text zum Suchen.

Künftig kompiliert pdfnotator selbst mit Typst als Rust-Bibliothek. Dadurch ist
zu jeder Stelle im PDF bekannt, aus welcher Quelldatei und Zeile sie stammt. Der
Agent bekommt diese Quellstelle zu jedem Kommentar mitgeliefert – bezogen auf
den Stand der Datei beim Abholen, nicht beim Kommentieren.

## Ziele

- Jeder Kommentar auf einem kompilierten `.typ`-Dokument trägt die zugehörige(n)
  Quellstelle(n) als `datei:zeile` (relativ zum Projekt-Root) plus kurzen
  Ausschnitt und einen Status, wie sicher die Angabe ist.
  - Textauswahl, Fläche: die Quellbereiche der Inhalte darunter, höchstens 3,
    Rest als Anzahl.
  - Skizze: pro Form (Pfeil: Anfang und Spitze).
  - Messung: die Stelle unter der Messung (typisch: `image(...)` eines Plans).
- Quellstellen bleiben gültig, wenn sich die Quelle zwischen Kommentieren und
  Abholen ändert (Agent arbeitet frühere Kommentare ab, Nutzer editiert selbst).
- Kompilieren ohne installiertes `typst`: pdfnotator bringt Typst 0.15.1 mit.
- Verhalten wie bisher: Speichern → Neukompilieren → Viewer lädt neu;
  Kompilierfehler im Viewer und im Agent-Text; `reply` meldet das Ergebnis der
  Kompilierung, die den Stand nach dem Edit des Agenten abdeckt.
- Packages wie beim CLI: `@preview` aus Typst Universe in denselben Cache,
  `@local` aus dem Datenordner; WASM-Plugins funktionieren.

## Nicht-Ziele

- Keine sichtbare Änderung der Oberfläche (kein ⌘-Klick in den Editor, keine
  Markierung von Agent-Änderungen). Unsichtbare Viewer-Änderungen (Revisionen
  mitschicken) gehören dazu.
- Keine Ausweichlösung über das externe `typst`.
- Keine anderen Formate (LaTeX, Markdown), kein HTML-Export, keine automatische
  Root-Erkennung.

## Anti-Ziele (wäre ein Fehlschlag, auch wenn es technisch läuft)

- **Falsche Quellstellen, die als sicher ausgegeben werden.** Lieber keine Angabe
  oder eine als unsicher markierte. Jede Stufe, die raten müsste, gibt einen
  schwächeren Status aus statt einer sicheren Stelle.
- Kompilieren spürbar langsamer als `typst watch`.
- Speicher wächst über eine lange Sitzung unbegrenzt.
- Ein Fehler oder Hänger in Typst legt die App lahm (Absturz, blockierte
  Dokumente, verlorene Kommentare).
- Der Agent wird mit Quellstellen überflutet.

## Randbedingungen

- Typst-Crates 0.15.1 (`typst`, `typst-pdf`, `typst-ide`, `typst-kit`), Apache-2.0.
- MSRV steigt von 1.90 auf 1.92.
- Muss auf macOS (universal), Windows und Linux (ubuntu-22.04) bauen; die
  Pflicht-Checks bleiben grün.
- Release-Profil ist `panic = "abort"`, `opt-level = "s"` – bleibt so für die
  App; Typst läuft deshalb in einem eigenen Prozess (s. u.).
- App wird voraussichtlich 15–25 MB größer; akzeptiert.
- Typst-Version an die App gekoppelt; Packages mit höherer
  `compiler`-Anforderung scheitern mit klarer Meldung. Akzeptiert.
- Agent-Protokoll bleibt kompatibel; neue Felder optional (`#[serde(default)]`).

## Ansätze

1. **Typst als Bibliothek einbetten, CLI entfernen (gewählt).** Ein Kompilierweg,
   exakte Zuordnung über die Spans im kompilierten Dokument.
2. _Hybrid: CLI kompiliert, Bibliothek nur für die Zuordnung._ Doppelt
   kompilieren, Versionen laufen auseinander. Verworfen.
3. _Suche des Zitats in den Quelldateien._ Ungenau, nichts für Flächen/Skizzen.
   Vom Nutzer verworfen.

Innerhalb von 1 (eigene Festlegung): Typst läuft in einem **Worker-Prozess**
statt im App-Prozess. Begründung: Mit `panic = "abort"` beendet ein Typst-Panic
sonst die ganze App; ein hängender Kompiliervorgang lässt sich in einem Thread
nicht abbrechen; der comemo-Cache ist prozessweit und würde zwischen Dokumenten
geteilt und erst spät geräumt. Ein Prozess lässt sich töten und neu starten, und
beim Schließen eines Dokuments ist sein Speicher sicher frei. Alternative wäre
`panic = "unwind"` im ganzen App-Prozess – löst Hänger und Speicher nicht.

Entscheidungen des Nutzers: Ansatz 1; Zuordnung nur für den Agenten; keine
CLI-Ausweichlösung.

## Architektur

```
App-Prozess                                   Worker-Prozess (pro .typ-Dokument)
──────────────────────────────────────────    ─────────────────────────────────
Document (document.rs)                        pdfnotator --typst-worker
  ├─ Worker-Steuerung (Start, Watchdog,  ⇄    ├─ World (typst-kit), Schriften
  │   Neustart, Generationsnummer)  stdio      ├─ Datei-Überwachung (notify)
  ├─ Revisionen: Metadaten + PDF-Datei  JSON   ├─ Kompilieren, PDF schreiben
  ├─ Leases der Viewer                 Zeilen  ├─ Revisionen: PagedDocument +
  ├─ Anker, Schnappschüsse, Umrechnung         │   Quelltexte
  └─ Agent-Text (mcp/text.rs)                  └─ Zuordnung Punkt/Fläche → Spans
```

- Der Worker ist dieselbe Binärdatei mit Startargument (`current_exe`), kein
  separates Programm. Kommunikation: zeilenweise JSON über stdin/stdout mit
  Anfrage-IDs; stderr wird geloggt. Große Daten (PDF) gehen über Dateien.
- Jede Worker-Instanz hat eine Generationsnummer. Nachrichten einer alten
  Generation (nach Neustart oder Neu-Öffnen) werden verworfen – so kann ein
  spät fertig gewordener alter Lauf nie einen neueren Stand überschreiben.

## Revisionen

Eine **Revision** ist eine erfolgreiche Kompilierung mit fortlaufender Nummer
(= heutige Dokument-`version`, monoton über Worker-Neustarts hinweg, vom
App-Prozess vergeben). Zu ihr gehören:

- die PDF-Bytes, abgelegt unveränderlich als Datei im App-Cache
  (`…/revisions/<doc>-<rev>.pdf`),
- im Worker: `PagedDocument` und die Quelltexte genau so, wie Typst sie gelesen
  hat (inkl. Hash pro Datei),
- im App-Prozess: Liste der Abhängigkeiten mit Inhalts-Hash.

Regeln:

- **Viewer laden Bytes und Revision zusammen.** `read_pdf` (Tauri und
  `/remote/pdf/…`) liefert die Revisionsdatei samt Revisionsnummer, nicht die
  `.pdf` neben der Quelle. Damit kann der Viewer nie Bytes einer neueren
  Revision unter einer älteren Nummer anzeigen.
- Die `.pdf` neben der Quelle wird zusätzlich geschrieben (temp + rename).
  Schlägt das fehl (z. B. Windows, Datei in Acrobat geöffnet), gilt die Revision
  trotzdem; Viewer und Agent bekommen eine Warnung.
- **Leases statt „letzte 3“:** Eine Revision wird gehalten, solange sie die
  neueste ist oder ein Viewer sie benutzt. Jeder Viewer (Desktop, jeder
  Remote-Client) meldet die Menge der Revisionen, die er gerade in Gebrauch hat
  (Canvas, Textebene, noch nicht abgeschickte Skizzen und Auswahlen), bei jeder
  Änderung. Remote-Leases verfallen 2 Minuten nach Verbindungsende. Obergrenze
  8 Revisionen pro Dokument; darüber wird die älteste verworfen, Kommentare zu
  ihr bekommen keine Quellstelle. Nicht mehr gehaltene Revisionen werden im
  Worker und als Datei gelöscht.
- Worker-Neustart verliert die Revisionen im Worker (PagedDocument). Kommentare
  zu solchen Revisionen bekommen keine Quellstelle; die Revisionsdateien bleiben,
  der Viewer zeigt weiter an.

## Viewer: welche Revision gilt

Der Viewer zeigt nicht immer eine einheitliche Revision: Die Textebene wird
verzögert getauscht (während Auswahl und Composer), Skizzen überleben
Neuladen. Deshalb wird die Revision **pro Geste** erfasst, nicht pro Kommentar:

- Canvas und Textebene jeder Seite tragen ihre Revision.
- Textauswahl: Revision der Textebene, aus der die Auswahl stammt. Liegen Teile
  der Auswahl in Textebenen unterschiedlicher Revision → keine Quellstelle.
- Fläche und Messung: Revision des Canvas beim Start der Geste.
- Skizze: Revision pro Form, beim Zeichnen der Form.
- Kommentar ohne Revision (z. B. alter, noch geöffneter Remote-Client) → keine
  Quellstelle, niemals „neueste“.
- Jede Box (`rects`, Flächen, Formen, Messpunkte) trägt ihre Seitennummer;
  Auswahlen über Seitengrenzen werden pro Seite zugeordnet.

## Zuordnung (im Worker)

Grundlage ist eine eigene Frame-Suche über das `PagedDocument` der Revision (nicht
`jump_from_click`, das bei Links URL/Position liefert). Sie berücksichtigt
Gruppen-Transformationen und Clipping wie `typst-ide`. Die Zuordnung benutzt nur
die Quelltexte der Revision, nie die laufende World (die kann gerade in einem
Download oder einer Kompilierung stecken).

- **Treffer sammeln:** Glyphen, Bilder und gefüllte Formen, deren Box zu
  mindestens 50 % in der Fläche liegt (Textauswahl: in einer der Zeilenboxen,
  vertikal mit 1 pt Toleranz). Für Punkte (Pfeil, Notiz, Messpunkt): das
  Element unter dem Punkt, sonst das nächstgelegene innerhalb 2 pt, sonst
  nichts.
- **Textauswahl = Fläche aus Zeilenboxen**, nicht „Anfang bis Ende“: eine Fußnote,
  ein Float oder eine Variable dazwischen würde sonst einen großen, falschen
  Zeilenbereich aufspannen.
- **Wörtlichkeitsprüfung:** Für Glyphen aus Text-Knoten (`Text`, `MathText`,
  `Str`) muss der Text der Glyphe zur Quelle an Span + Offset passen
  (normalisiert: typografische Anführungszeichen, Bindestrich/Silbentrennung,
  Ligaturen, Groß-/Kleinschreibung, Leerraum). Sonst stammt der Text nicht
  wörtlich von dort (Inhaltsverzeichnis, laufende Kopfzeile aus `query`,
  Literaturverzeichnis aus `.bib`, Zitat-/Fußnotenmarken, `#let`-Werte, die
  per Show-Regel umgebaut werden) → Status `generated`, gemeldet als „erzeugt
  von `<Aufruf>` in datei:zeile“, nie als `exact`.
- Spans ohne Datei (`detached`) → nicht gemeldet.
- **Verschmelzen:** pro Datei zu Zeilenbereichen (Lücke ≤ 3 Zeilen); Reihenfolge
  nach Position auf der Seite; höchstens 3 Bereiche, Rest als Anzahl.
  Skizzen-Rechteck/Freihand: nur der größte Bereich.
- **Packages:** `@preview` (und andere Namespaces aus dem Package-Cache) →
  Status `package`, gemeldet als `@preview/name:version/datei:zeile` („nicht
  bearbeiten – Aufruf im eigenen Dokument ändern“). Eine Aufrufstelle nur, wenn
  sie aus Treffern eigener Dateien in derselben Fläche stammt. **`@local`** gilt
  als eigene Datei (echter Pfad, wird umgerechnet), weil es meist das eigene
  Template ist.
- Seitenverhältnis der Revision ≠ dem, was der Viewer gemeldet hat (> 0,5 %)
  → keine Quellstelle.
- Budget: < 20 ms pro Kommentar.

## Quellstellen über Änderungen hinweg (im App-Prozess)

1. **Anker** beim Eingang des Kommentars: `{ datei, byte-bereich, revision }`
   plus Schnappschuss des Dateiinhalts dieser Revision (inhaltsadressiert;
   der Worker liefert ihn mit dem Zuordnungsergebnis).
2. **Versionskette statt eines großen Diffs:** Der App-Prozess merkt sich jeden
   Inhaltsstand der Abhängigkeitsdateien, den der Worker beim Kompilieren liest
   (auch bei fehlgeschlagenen Kompilierungen), als Kette pro Datei. Umrechnung
   = Hintereinanderausführen kleiner Diffs zwischen aufeinanderfolgenden Ständen,
   zuletzt bis zum aktuellen Inhalt auf der Platte.
3. **Diff:** Patience-Algorithmus (`similar`), Zeilenenden CRLF/LF gleich,
   UTF-8-BOM wie bei Typst entfernt. Jede Datei wird pro Abholung genau einmal
   gelesen, damit alle Kommentare einer Charge denselben Stand sehen.
4. **Status** pro Quellstelle:
   - `exact` – Datei seit dem Kommentar unverändert.
   - `moved` – kommentierte Zeilen unverändert, nur verschoben; **nur** wenn die
     Zuordnung eindeutig ist: Die Ankerzeilen samt je einer Kontextzeile davor
     und danach kommen im neuen Inhalt genau einmal vor, oder jeder Schritt der
     Kette ordnet sie eindeutig zu. Hat ein Diff sein Zeitlimit erreicht oder
     ist die Zuordnung mehrdeutig (`]`, Leerzeilen, gleiche Tabellenzeilen) →
     `uncertain`.
   - `edited` – kommentierte Zeilen geändert; angegeben wird, wo der ersetzende
     Block jetzt steht, plus alter Ausschnitt.
   - `deleted` – Zeilen ersatzlos weg; alte Stelle + alter Ausschnitt.
   - `uncertain` – wie oben, oder Datei fehlt/unlesbar/kein UTF-8; alte Stelle
     - alter Ausschnitt, „Stand beim Kommentieren – bitte suchen“.
   - `generated`, `package` – s. Zuordnung (werden ebenfalls umgerechnet).
     Verschobene Absätze in andere Dateien werden nicht verfolgt (→ `deleted`).
5. **Charge:** Nach der Übergabe kann pdfnotator nichts mehr korrigieren. Der
   Agent-Text sagt: „Zeilennummern gelten für den Stand beim Abholen. Arbeite pro
   Datei von unten nach oben oder hole mit `get_comments(ids)` aktuelle
   Zeilennummern.“ `get_comments` rechnet jedes Mal neu um.
6. **Reihenfolge:** Kommentare werden sofort in Nutzerreihenfolge eingereiht;
   die Zuordnung läuft asynchron. Die Abholung wartet auf noch laufende
   Zuordnungen (höchstens 2 s, danach ohne Quellstelle).
7. **Aufräumen:** Ketten und Schnappschüsse leben, solange ein nicht erledigter
   Kommentar sie braucht, höchstens bis zum Schließen des Dokuments; Obergrenze
   64 MB pro Prozess, darüber fallen die ältesten Anker auf `uncertain`.

- Budget: < 10 ms pro Umrechnung bei Dateien bis 10 000 Zeilen.

## Kompilieren (im Worker)

- Eigene `World` auf Basis von `typst-kit` (`FileStore` + `SystemFiles`,
  `FontStore`, Packages, `datetime`).
- **Schriften** sucht jeder Worker beim Start; damit das nicht jedes Öffnen
  verzögert, legt der App-Prozess beim ersten Mal einen Schriftindex im Cache ab
  (Pfad, Index, Änderungszeit), den Worker wiederverwenden. (Falls der Index sich
  als unnötig erweist, weil die Suche schnell genug ist: weglassen – Kriterium
  < 300 ms Worker-Start.) `TYPST_FONT_PATHS`, `TYPST_IGNORE_SYSTEM_FONTS`,
  `TYPST_PACKAGE_PATH`, `TYPST_PACKAGE_CACHE_PATH` wie im CLI.
- **Überwachung:** `notify` direkt mit Stopp-Kanal (nicht der `typst-kit`-
  Watcher: der blockiert ohne Abbruchmöglichkeit). Alle Abhängigkeiten der
  letzten Kompilierung, eigene Dateien und `@local`, nicht der `@preview`-Cache.
  Weiterlaufen nach atomarem Speichern (Umbenennen). Entprellen; Änderungen
  während einer Kompilierung → genau ein Nachlauf.
- **Downloader:** eigener `Downloader` (Trait ist öffentlich) auf `ureq` 3 +
  rustls mit Zeitlimits (Verbindung 10 s, Lesen 30 s ohne Daten). Keine
  OpenSSL-Abhängigkeit, kein zweites `ureq`. Offline → Meldung nennt Package
  und „keine Verbindung“.
- **Fehler:** `datei:zeile:spalte: error: meldung` plus `hint:`-Zeilen, höchstens
  10. **Warnungen** gelten als Erfolg, werden aber kompakt gemeldet (höchstens 5),
  damit z. B. eine fehlende Schrift nicht unbemerkt durch eine Ersatzschrift
  ersetzt wird.
- `root`: Parameter von `open_pdf`, sonst Ordner der Datei; Typst liest nur
  innerhalb des Roots.
- Nach jeder Kompilierung `comemo::evict(10)` (wirkt nur auf diesen Worker).
- Optimierung: Typst-Crates und ihre schweren Abhängigkeiten (`comemo`,
  `krilla` u. a.) per Profil-Override mit `opt-level = 3` im Release und
  `opt-level = 2` im Dev-Profil, sonst sind `tauri dev` und Tests um ein
  Vielfaches langsamer.

## Worker-Steuerung (im App-Prozess)

- **Panic/Absturz:** Worker endet → Fehlermeldung „interner Typst-Fehler“ (mit
  der Panic-Meldung aus stderr), letzte Revision bleibt angezeigt. Neustart erst
  beim nächsten Speichern (kein Neustart-Karussell).
- **Hänger:** läuft eine Kompilierung > 30 s, melden Viewer und Agent
  „Kompilierung läuft seit …“. Kommt währenddessen eine neue Änderung, wird der
  Worker getötet und neu gestartet, damit die Korrektur kompiliert wird.
  Ohne neue Änderung: nach 5 min töten, Fehler melden.
- **Erstes Kompilieren mit Download** über `FIRST_COMPILE_TIMEOUT` hinaus:
  `open_pdf` meldet „kompiliert noch (lädt Packages)“ statt eines Fehlers.
- **Dokument schließen / App beenden:** Worker beenden (stdin schließen, nach
  1 s töten), Revisionsdateien löschen.
- `reply` / „ist die Kompilierung aktuell?“: Inhalts-Hashes der Abhängigkeiten
  der letzten Kompilierung mit der Platte vergleichen (nicht mtime der
  Hauptdatei). Weicht etwas ab, auf die Kompilierung warten, die diesen Stand
  abdeckt (der Worker meldet pro Lauf die gelesenen Hashes), höchstens bis zum
  bisherigen Zeitlimit; erst dann das Ergebnis melden.
- `PDFNOTATOR_TYPST`, `find_typst`, `typst.rs` und der Log-Parser entfallen.

## Protokoll und Agent-Text

- Viewer → Backend: pro Kommentar Revision(en) pro Geste, `rects` mit Seite,
  Messpunkte; Lease-Meldungen. Alles optional.
- `FeedbackItem` (vom Backend befüllt, `#[serde(default)]`): `source:
  Vec<SourceRef>`, `source_more: u32`; Skizzen-Formen `source: Vec<SourceRef>`;
  `SourceRef { file, line_start, line_end, snippet, status, old_snippet?,
  via? }` (`via` = erzeugender Aufruf bei `generated`). Anker bleiben intern.
- Agent-Text, je eine Zeile unter dem Kopf, z. B.:
  - `Source: kapitel2.typ:118–120 – "Die Fliesen werden …"`
  - `Source: kapitel2.typ:131–133 (moved; was 118–120) – "Die Fliesen …"`
  - `Source: kapitel2.typ:131 (edited since the comment; was: "Die Fliesen …")`
  - `Source: kapitel2.typ:118 (deleted since the comment; was: "…")`
  - `Source: kapitel2.typ:118 (uncertain – as of the comment; search for: "…")`
  - `Source: generated by #outline() at main.typ:12 (text from kapitel2.typ:40)`
  - `Source: @preview/cetz:0.4.2/src/draw.typ:40 (package – change the call in your document)`
  - Ausschnitte ~60 Zeichen; Skizzen pro Form; am Ende jeder Charge der Hinweis
    zur Reihenfolge.
- Tool-Beschreibungen/Server-Instructions entsprechend; `open_pdf` ohne
  „typst watch“.

## Doku und Release

- README: Typst muss nicht mehr installiert werden; `PDFNOTATOR_TYPST`
  streichen; Quellstellen erwähnen.
- Scoop-Manifest: `notes`/`suggest` für Typst im Release-Workflow entfernen
  (Homebrew-Cask hat keine Typst-Abhängigkeit).
- CI: `setup-typst` entfällt.
- CHANGELOG; Release als 0.11.0.

## Tests

- **Zuordnung:** Projekt mit Import, Template, Bild, Formel, Link, gedrehtem
  Text, Fußnote, Inhaltsverzeichnis, Literaturverzeichnis, `@preview`- und
  `@local`-Package; Auswahl über Fußnote (kein riesiger Bereich); Auswahl über
  zwei Seiten; leere Fläche → nichts; Inhaltsverzeichnis → `generated`.
- **Umrechnung (ohne Typst):** alle Status; Mehrdeutigkeit (wiederholte `]`,
  Leerzeilen, gleiche Tabellenzeilen) → nie `moved` an falscher Stelle;
  BOM; CRLF↔LF; Eigenschaftstest prüft die **Position** gegen die bekannte
  wahre Position (zufällige Einfügungen/Löschungen inkl. wiederholter Zeilen),
  erlaubt sind nur „richtig“ oder ein schwächerer Status.
- **Revisionen/Viewer:** Auswahl auf v5, während v6 lädt → Zuordnung gegen v5;
  Skizze über mehrere Neuladungen; Lease verhindert Verwerfen; Kommentar ohne
  Revision → nichts; `read_pdf` liefert Bytes und Revision konsistent.
- **Worker:** Panic → Meldung, App läuft, Neustart beim nächsten Speichern;
  Hänger + neue Änderung → Neustart, Korrektur wird kompiliert; alte Generation
  kann nichts überschreiben; Schließen beendet Worker und räumt Dateien.
- **Kompilieren:** Fehler mit Zeilenangabe; atomares Speichern; Änderung
  während Kompilierung → genau ein Nachlauf; Warnung bei fehlender Schrift;
  `reply` direkt nach Speichern einer eingebundenen Datei mit Fehler meldet den
  Fehler; `.pdf` gesperrt → Revision gilt, Warnung.
- **Ende zu Ende:** App per Playwright/Remote-UI mit `examples/report.typ`;
  c2 abgeschickt, während der Agent c1 einarbeitet (Zeilen davor eingefügt) →
  c2 kommt mit `moved` und richtiger Zeile.
- **Performance:** Kompilierzeit nach kleiner Änderung vs. `typst watch`
  (Release-Build); Worker-Start; Budgets für Zuordnung und Umrechnung.

## Dem Builder überlassen

- Modulaufteilung, Nachrichtenformat Worker ⇄ App im Detail, Entprellzeit.
- Details des Verschmelzens, der Kandidatenwahl und der Normalisierung bei der
  Wörtlichkeitsprüfung im Rahmen der Regeln oben.
- Ob der Schriftindex nötig ist (Kriterium s. o.).
