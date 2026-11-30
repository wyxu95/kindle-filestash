self.onmessage = async ({data}) => {
  try {
    const base = new URL("./runtime/", self.location.href).href;
    importScripts(base + "pyodide.js");
    const py = await loadPyodide({indexURL:base});
    await py.loadPackage(["lxml","pillow","sqlite3","beautifulsoup4"]);
    const archive = await fetch(new URL("./decoder.zip", self.location.href));
    if (!archive.ok) throw Error("无法加载笔记解码器");
    py.unpackArchive(await archive.arrayBuffer(), "zip", {extractDir:"/decoder"});
    py.FS.mkdir("/notebook");
    py.FS.writeFile("/notebook/nbk", new Uint8Array(data));
    const result = py.runPython(`
import sys, json
sys.path.insert(0, "/decoder")
from kfxlib.yj_book import YJ_Book
from nbk_to_pdf import _epub_pages
book = YJ_Book("/notebook")
book.decode_book()
order = next(o for o in book.fragments.get("$538").value["$169"] if str(o.get("$178")) != "note_template_collection")
ids = list(map(str, order["$170"]))
epub = book.convert_to_epub()
pages = _epub_pages(epub)
if not pages or len(ids) != len(pages):
    raise ValueError("无法确认笔记页面顺序")
json.dumps([{"id": i, "layers":[v.decode("utf-8") for v in spec.layers]} for i, (_, spec) in zip(ids, pages)])
`);
    self.postMessage({pages:JSON.parse(result)});
  } catch(e) { self.postMessage({error:String(e.message || e).slice(-700)}); }
};
