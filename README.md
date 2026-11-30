# Filestash for Kindle Scribe

A read-only Filestash backend and a browser-side notebook viewer for a rooted Kindle Scribe 3. Open an original notebook to decode it in a Web Worker using Pyodide (WebAssembly), Scribe Library and kfxlib. The Kindle serves the plugin, its dependencies, notebook bytes and WAVs over the LAN. No Mac conversion service is required.

The home directory browses /mnt/userstore read-only. The 电子书 shortcut opens the real edata/documents folder. The 笔记本 shortcut lists locally present notebooks by title; 录音 groups WAV files by notebook. The viewer has a recordings sidebar and downloads for the original .nbk and a PDF. PDF export composites each page’s SVG layers in reading order in the browser at a 2480-pixel long edge. The sidebar groups recordings by page when possible and also includes unassigned clips. SSH settings, application credentials, session stores and symlinks are excluded from file access. A busy notebook with an active journal may need to be reopened after the editor finishes saving. Recordings are fetched directly from the recorder’s directory. Page-specific links require a WAV already associated with a stable note ID; notebook-only recordings appear in the recordings folder.

## Build

Run `./build.sh` on a build host with Git, Go and Python 3. The script fetches pinned Filestash and Scribe Library commits. Outputs are `build/filestash-server` for a 64-bit ARM Linux kernel and `build/kindle-notebook.zip`, the xdg-open viewer plugin with local WebAssembly packages. The build host needs Internet access. No notebook data is used by the build.

## Device layout

The installation directory is `/mnt/userstore/extensions/notebook-filestash`. Install the executable as `filestash`, the launcher as `start.sh`, and the ZIP under `data/state/plugins/`. Create `data/cache` and `data/state/{config,db,log,plugins}` (individual directories on shells without brace expansion), writable by the Kindle framework user. The service reads a SHA-256 hex digest of the viewer password from `login.sha256` in the installation directory. Use a strong random password and make the digest readable only to the service and root. Configure Filestash with one connection of type `kindle` and label `Kindle`, a separate random bcrypt admin credential, and file sharing disabled.

Start `./start.sh 8090` with the port free. This launcher runs the server as the framework user; it does not register an automatic boot job. After rebuilding, stop the running instance and replace both artifacts before restarting. Use the viewer only on a trusted LAN over HTTP or place it behind HTTPS.

## Upstream

* [Filestash](https://github.com/mickael-kerjean/filestash) — AGPLv3.
* [Scribe Library](https://github.com/technolaaji/scribe-library) and its vendored kfxlib — GPLv3.
* [Pyodide](https://pyodide.org/) and its packages carry their upstream licenses.
