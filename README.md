# Filestash for Kindle Scribe

A Filestash backend and a browser-side pure-Rust WebAssembly engine for a rooted Kindle Scribe 3. No Python, Pyodide, Calibre or external Mac conversion service is required.

The home directory browses `/mnt/userstore`. The **电子书** shortcut opens the real `edata/documents` folder. The **笔记本** shortcut lists locally present notebooks by title; **录音** groups WAV files by notebook. Opening an original `.nbk` notebook decodes KDF SQLite, Amazon Ion fragments, page templates and handwritten strokes in a Web Worker using pure-Rust WebAssembly (`kindle_wasm.wasm`) in milliseconds. The viewer includes a recordings sidebar, original `.nbk` download, and client-side PDF export compositing each page's SVG layers at a 2480-pixel long edge. SSH settings, application credentials, session stores and symlinks are excluded from file access.

## Uploads and deletion

In **电子书** or `edata/documents` (excluding `Recordings`):

* **EPUB, DOCX, HTML/HTM, TXT, Markdown, RTF, PNG/JPEG/GIF**: converted in the browser via pure-Rust WebAssembly (`boko` + `doc2epub`) to a **PDOC-tagged KFX** book before upload — enabling covers, enhanced typesetting, and **Active Canvas** handwriting on Kindle Scribe 3. Legacy binary `.doc` files are rejected with a clear prompt to save as `.docx`.
* **PDF**: uploaded byte-for-byte unchanged so Kindle Scribe 3's built-in on-device conversion (`ON_DEVICE_CONVERSION` / `YJOP`) handles direct handwriting and highlights while preserving the original layout.
* **MOBI, AZW3, AZW, PRC**: format is preserved; the backend performs a lossless 4-byte in-place `EXTH 501` patch (`EBOK → PDOC`) on the staged file so library covers display properly and sideloads are not auto-deleted by Amazon.
* **KFX**: uploaded byte-for-byte unchanged.
* Non-browser `.epub` uploads (e.g. `curl`) still fall back to on-device `kindle-cli` (PDOC AZW3).

Book uploads pre-check destination collisions, stage and convert outside the catalog lock, publish atomically with `RENAME_NOREPLACE`, trigger `com.lab126.scanner reScanFile`, and confirm the book enters `/var/local/cc.db`. Deleting a book unlinks it through `/mnt/us/documents`, confirms removal from `cc.db`, and safely removes its orphaned `<book>.sdr` sidecar directory (including Scribe on-device PDF conversion caches) without following symlinks.

Ordinary user-data folders support upload, replacement, empty-directory removal and file deletion. Existing notebook/page groups in **录音** accept WAV uploads. Native handwritten notebooks remain read-only for import/deletion.

## Driverless Printing (`Ctrl+P` / `Cmd+P`)

`kindle-ipp` is a zero-C-dependency pure-Rust **IPP Everywhere / AirPrint + mDNS** print server (~500 KB static ARM64 binary) that runs directly on the Kindle on standard IPP port `631` (as user `framework` via `cap_net_bind_service=+ep`).

When you print any webpage, document, or image from macOS, Windows, Linux, or iOS, the OS renders it to a borderless 300 dpi PDF and sends it over IPP to `ipp://<kindle-ip>:631/ipp/print`. `kindle-ipp` validates the `%PDF-` payload, losslessly trims excess white margins via PDF `/CropBox` (supporting both vector text/paths and full-page raster images while keeping uniform scale across pages; disable with `KINDLE_IPP_NO_CROP=1` or tune padding via `KINDLE_IPP_CROP_MARGIN_PT`), sanitizes the job title (including CJK titles), avoids filename collisions (`Title (2).pdf`), atomically publishes it into `/mnt/userstore/edata/documents/printer/`, triggers `com.lab126.scanner reScanFile`, and confirms entry in `/var/local/cc.db`. On Kindle Scribe 3, the firmware's on-device `PdfBookConverter` (`YJOP`) then automatically converts the PDF into a Print Replica `book.kdf` (~1s for typical papers) with native direct-on-page stylus writing.

* **Same LAN (Bonjour / AirPrint)**: Automatically advertised via mDNS (`_ipp._tcp.local` & `_universal._sub._ipp._tcp.local`) as `Kindle Scribe` — add directly from macOS System Settings → Printers, Windows Printers & Scanners, or iOS Print sheet.
* **Direct IP / VPN / Mesh (e.g. Tailscale/Landu)**:
  * **macOS / Linux**: `lpadmin -p Kindle-Scribe -v ipp://<kindle-ip>:631/ipp/print -m everywhere -E`
  * **Windows 10/11**: Settings → Printers & scanners → Add manually → *Select a shared printer by name*: `http://<kindle-ip>:631/ipp/print` (uses built-in Microsoft IPP Class Driver).
* Status page & recent jobs: `http://<kindle-ip>:631/`.

## Build

Run `./build.sh` on a build host with Git, Go, Rust (`wasm32-unknown-unknown` and `aarch64-unknown-linux-musl` targets), `curl`, `tar` and `zip`. No Python is required. Outputs include:

* `build/filestash-server` — 64-bit ARM Linux Filestash server with embedded `kindle_wasm.wasm` and `kindle_worker.js`.
* `build/kindle-ipp` — static 64-bit ARM Linux pure-Rust IPP Everywhere / AirPrint + mDNS print server.
* `build/kindle-notebook.zip` — lightweight xdg-open viewer plugin using the embedded Rust WASM decoder.
* `build/kindle-cli` — fallback on-device EPUB→AZW3 converter for non-browser clients.

## Device layout

The installation directory is `/mnt/userstore/extensions/notebook-filestash`. Install `kindle-cli` and `kindle-ipp` alongside the server executable `filestash`, the launcher as `start.sh`, and `kindle-notebook.zip` under `data/state/plugins/`. Start `./start.sh 8090` with the port free (it automatically grants `cap_net_bind_service` and launches `kindle-ipp` on port `631` alongside Filestash). Use only on a trusted LAN or private mesh/VPN.

## Upstream

* [Filestash](https://github.com/mickael-kerjean/filestash) — AGPLv3.
* [boko](https://github.com/zacharydenton/boko) — GPLv3+.
* [kindle-cli](https://github.com/seapy/kindle-cli) — MIT.
* [pdf-lib](https://pdf-lib.js.org/) — MIT.
