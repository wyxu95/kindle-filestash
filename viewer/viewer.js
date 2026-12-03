import { onDestroy } from "../../lib/skeleton/index.js";

function node(tag, text) {
  const el = document.createElement(tag);
  if (text !== undefined) el.textContent = text;
  return el;
}

export default async function(render, {getFilename, getDownloadUrl}) {
  const filename = getFilename();
  const fileURL = new URL(getDownloadUrl(false), document.baseURI);
  const source = fileURL.searchParams.get("path") || "";
  const title = filename.replace(/\.nbk$/i, "");
  const native = /^\/edata\/\.notebooks\/([^/]+)\/nbk$/.exec(source);
  const audioDir = native ? "/edata/documents/Recordings/" + native[1] :
    source.startsWith("/笔记本/") ? "/录音/" + title : null;
  function api(op, path) {
    const url = new URL(fileURL);
    url.pathname = url.pathname.replace(/\/cat$/, "/" + op);
    url.searchParams.set("path", path);
    url.searchParams.delete("name");
    return url;
  }
  function download(label, url, name) {
    const a = node("a", label);
    a.href = url;
    a.download = name;
    return a;
  }

  const layout = node("section");
  layout.className = "kindle-reader";
  const style = node("style");
  style.textContent = `
    .kindle-reader{width:100%;height:100%;display:grid;grid-template-columns:minmax(0,1fr) minmax(230px,300px);overflow:hidden}
    .kindle-reader main,.kindle-reader aside{overflow:auto;padding:16px;min-height:0;box-sizing:border-box}
    .kindle-reader main{background:#eee;color:#262626}
    .kindle-reader article{max-width:820px;margin:0 auto 22px}
    .kindle-reader h3{font-size:1rem;margin:12px 0 8px}
    .kindle-reader .sheet{display:grid;background:white;border:1px solid #bbb}
    .kindle-reader .sheet img{grid-area:1/1;width:100%;height:auto}
    .kindle-reader aside{border-inline-start:1px solid #aaa6}
    .kindle-reader aside a{display:block;margin:.45em 0;overflow-wrap:anywhere;text-decoration:underline}
    .kindle-reader aside .clip-row{display:flex;align-items:center;justify-content:space-between;gap:8px;margin:.35em 0}
    .kindle-reader aside .clip-row a{margin:0;flex:1 1 auto;min-width:0}
    .kindle-reader aside .clip-del{flex:0 0 auto;border:1px solid #bbb;background:transparent;color:#666;border-radius:4px;width:24px;height:24px;line-height:20px;padding:0;cursor:pointer;font-size:15px}
    .kindle-reader aside .clip-del:hover:not(:disabled){border-color:#c62828;color:#c62828;background:#fdecea}
    .kindle-reader aside .clip-del:disabled{opacity:.45;cursor:wait}
    .kindle-reader aside .clip-err{color:#c62828;font-size:.85rem;margin:.35em 0}
    .kindle-reader aside h2{font-size:1.1rem;margin:1.2em 0 .6em}
    @media(max-width:650px){.kindle-reader{grid-template-columns:1fr;grid-template-rows:auto minmax(0,1fr)}
      .kindle-reader aside{grid-row:1;max-height:30vh;padding:8px 16px;border-bottom:1px solid #aaa6}
      .kindle-reader aside h2{margin:.4em 0}.kindle-reader main{grid-row:2}}
  `;
  const main = node("main"), aside = node("aside"), groups = node("div"), clipError = node("p");
  clipError.className = "clip-err"; clipError.setAttribute("role", "alert");
  const status = node("p", "正在浏览器中解码笔记…");
  main.append(status);
  aside.setAttribute("aria-label", "笔记文件和录音");
  const pdfButton = node("button", "下载 PDF");
  pdfButton.type = "button"; pdfButton.disabled = true;
  const pdfStatus = node("small"); pdfStatus.setAttribute("role","status");
  aside.append(download("下载原始笔记 (.nbk)", fileURL, native ? native[1]+".nbk" : filename),
    pdfButton, pdfStatus, node("h2", "本笔记录音"), clipError, groups);
  layout.append(style, main, aside);
  render(layout);

  const abort = new AbortController(), urls = [];
  const opts = {signal:abort.signal,headers:{"X-Requested-With":"XmlHttpRequest"}};
  async function list(dir) {
    const r = await fetch(api("ls", dir + "/"), opts);
    if (r.status === 404) return [];
    if (!r.ok) throw Error("无法读取录音列表 ("+r.status+")");
    const j = await r.json();
    return j.results || j.result || [];
  }
  const recordings = (async () => {
    if (!audioDir) return [];
    const roots = await list(audioDir);
    const out = [];
    for (const item of roots) {
      if (item.type === "directory") {
        const dir = audioDir+"/"+item.name;
        for (const f of await list(dir)) if (/\.wav$/i.test(f.name))
          out.push({page:item.name, name:f.name, path:dir+"/"+f.name});
      } else if (/\.wav$/i.test(item.name)) out.push({page:"未关联页",name:item.name,path:audioDir+"/"+item.name});
    }
    return out;
  })();
  let pages = [];
  pdfButton.onclick = async () => {
    pdfButton.disabled = true; pdfStatus.textContent = " 正在准备…";
    try {
      const {notebookPdf} = await import("./pdf.js");
      const blob = await notebookPdf(pages, title, abort.signal, (n,total)=>{pdfStatus.textContent=" 正在导出 "+n+"/"+total+" 页"});
      if (abort.signal.aborted) return;
      const url = URL.createObjectURL(blob);
      const link = download("",url,(native?native[1]:title)+".pdf");
      aside.append(link); link.click(); link.remove();
      setTimeout(()=>URL.revokeObjectURL(url),60000);
      pdfStatus.textContent = "";
    } catch(e) { if(!abort.signal.aborted) pdfStatus.textContent=" 导出失败："+e.message; }
    finally { if(!abort.signal.aborted) pdfButton.disabled=false; }
  };
  let currentClips = null;
  async function deleteRecording(clip, btn) {
    if (!confirm("确定删除录音「" + clip.name + "」吗？")) return;
    btn.disabled = true;
    clipError.textContent = "";
    try {
      const r = await fetch(api("rm", clip.path), {
        method: "POST",
        signal: abort.signal,
        headers: {"X-Requested-With": "XmlHttpRequest"},
      });
      if (!r.ok) {
        let detail = String(r.status);
        try {
          const j = await r.json();
          if (j && j.message) detail = j.message;
        } catch {}
        throw Error("删除失败 (" + detail + ")");
      }
      if (Array.isArray(currentClips)) {
        currentClips = currentClips.filter(c => c.path !== clip.path);
        showRecordings(currentClips);
      }
    } catch (e) {
      if (!abort.signal.aborted) {
        clipError.textContent = e.message || "删除失败";
        btn.disabled = false;
      }
    }
  }
  function showRecordings(clips) {
    currentClips = clips;
    groups.replaceChildren();
    if (!clips.length) {groups.append(node("p","暂无录音"));return}
    const numbers = new Map(pages.map((p,i)=>[p.id,i+1]));
    const groupNames=[...new Set(clips.map(c=>c.page))];
    groupNames.sort((a,b)=>(numbers.get(a)??Infinity)-(numbers.get(b)??Infinity)||a.localeCompare(b));
    for (const key of groupNames) {
      groups.append(node("h3",numbers.has(key)?"第 "+numbers.get(key)+" 页":key==="未关联页"?key:"页号待核对 · "+key));
      for (const clip of clips.filter(c=>c.page===key)) {
        const row = node("div");
        row.className = "clip-row";
        const del = node("button", "×");
        del.type = "button";
        del.className = "clip-del";
        del.title = "删除录音";
        del.setAttribute("aria-label", "删除录音 " + clip.name);
        del.onclick = () => deleteRecording(clip, del);
        row.append(download(clip.name, api("cat", clip.path), clip.name), del);
        groups.append(row);
      }
    }
  }
  const refresh = () => (currentClips !== null ? Promise.resolve(currentClips) : recordings)
    .then(showRecordings)
    .catch(e=>{if(!abort.signal.aborted)groups.textContent=e.message});
  refresh();
  const worker = new Worker(new URL("./worker.js",import.meta.url));
  onDestroy(()=>{abort.abort();worker.terminate();for(const u of urls)URL.revokeObjectURL(u)});
  worker.onerror=e=>{status.textContent="解码器加载失败："+e.message;worker.terminate()};
  worker.onmessage=({data})=>{
    worker.terminate();
    if(data.error){status.textContent="无法预览："+data.error;return}
    pages=data.pages;
    pdfButton.disabled = pages.length === 0;
    status.textContent=(native?"笔记本":title)+" · "+pages.length+" 页";
    for(const [i,page] of pages.entries()){
      const article=node("article"), sheet=node("div");sheet.className="sheet";
      for(const svg of page.layers){
        const img=node("img");img.alt="";
        const u=URL.createObjectURL(new Blob([svg],{type:"image/svg+xml"}));urls.push(u);img.src=u;sheet.append(img);
      }
      article.append(node("h3","第 "+(i+1)+" 页"),sheet);main.append(article);
    }
    refresh();
  };
  try {
    const r=await fetch(fileURL,opts);if(!r.ok)throw Error("无法读取笔记 ("+r.status+")");
    const b=await r.arrayBuffer();worker.postMessage(b,[b]);
  }catch(e){worker.terminate();if(e.name!=="AbortError")status.textContent=e.message}
}
