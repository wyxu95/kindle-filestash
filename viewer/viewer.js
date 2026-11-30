import { onDestroy } from "../../lib/skeleton/index.js";
export default async function(render, {getFilename, getDownloadUrl}) {
  const pane = document.createElement("section");
  pane.style.cssText = "width:100%;height:100%;overflow:auto;background:#eee;padding:12px;box-sizing:border-box";
  const status = document.createElement("p"); status.textContent = "正在浏览器中解码笔记…";
  pane.append(status); render(pane);
  const worker = new Worker(new URL("./worker.js", import.meta.url));
  const abort = new AbortController(), urls = [];
  onDestroy(() => {abort.abort();worker.terminate();for(const u of urls) URL.revokeObjectURL(u)});
  const fileURL = new URL(getDownloadUrl(false), document.baseURI);
  const book = getFilename().replace(/\.nbk$/i,"");
  function fileApi(op, path) {
    const u=new URL(fileURL);u.pathname=u.pathname.replace(/\/cat$/, "/"+op);
    u.searchParams.set("path",path);u.searchParams.delete("name");return u;
  }
  const opts={signal:abort.signal,headers:{"X-Requested-With":"XmlHttpRequest"}};
  worker.onerror = e => {status.textContent="解码器加载失败："+e.message;worker.terminate()};
  worker.onmessage = async ({data}) => {
    worker.terminate();
    if(data.error){status.textContent="无法预览："+data.error;return}
    status.textContent=book+" · "+data.pages.length+" 页";
    for(const [idx,page] of data.pages.entries()){
      const article=document.createElement("article");article.style.cssText="max-width:820px;margin:0 auto 22px";
      const heading=document.createElement("h3");heading.textContent="第 "+(idx+1)+" 页";
      const sheet=document.createElement("div");sheet.style.cssText="display:grid;background:white;border:1px solid #bbb";
      for(const svg of page.layers){
        const img=document.createElement("img");img.alt="";img.style.cssText="grid-area:1/1;width:100%;height:auto";
        const u=URL.createObjectURL(new Blob([svg],{type:"image/svg+xml"}));urls.push(u);img.src=u;sheet.append(img);
      }
      const recordings=document.createElement("div");
      article.append(heading,sheet,recordings);pane.append(article);
      const dir="/录音/"+book+"/"+page.id+"/";
      fetch(fileApi("ls",dir),opts).then(async r=>{
        if(!r.ok)return;
        const list=await r.json();
        for(const item of list.results || list.result || []){
          if(!item.name?.endsWith(".wav"))continue;
          const a=document.createElement("a");a.href=fileApi("cat",dir+item.name);a.download=item.name;
          a.textContent="下载录音 · "+item.name;a.style.display="block";recordings.append(a);
        }
      }).catch(()=>{});
    }
  };
  try {
    const r=await fetch(fileURL,opts);if(!r.ok)throw Error("无法读取笔记 ("+r.status+")");
    const b=await r.arrayBuffer();worker.postMessage(b,[b]);
  } catch(e){worker.terminate();if(e.name!=="AbortError")status.textContent=e.message}
}
