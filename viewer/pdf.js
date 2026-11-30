// Compose the same SVG layers as the viewer at print resolution, one page at a time.
export async function notebookPdf(pages, title, signal, progress) {
  const {PDFDocument} = await import("./pdf-lib.js");
  const pdf = await PDFDocument.create();
  pdf.setTitle(title);
  const canvas = document.createElement("canvas");
  try {
    for (const [i, page] of pages.entries()) {
      signal.throwIfAborted();
      progress(i + 1, pages.length);
      const layers = page.layers.map(svg => new DOMParser().parseFromString(svg, "image/svg+xml").documentElement);
      const vb = layers[0]?.getAttribute("viewBox")?.trim().split(/[ ,]+/).map(Number);
      if (!vb || vb.length !== 4 || !vb.every(Number.isFinite) || vb[2] <= 0 || vb[3] <= 0)
        throw Error("无法确定第 "+(i+1)+" 页的尺寸");
      const scale = 2480 / Math.max(vb[2], vb[3]);
      canvas.width = Math.max(1, Math.round(vb[2]*scale));
      canvas.height = Math.max(1, Math.round(vb[3]*scale));
      const ctx = canvas.getContext("2d", {alpha:false});
      ctx.fillStyle = "white";
      ctx.fillRect(0, 0, canvas.width, canvas.height);
      for (const root of layers) {
        root.setAttribute("width", canvas.width);
        root.setAttribute("height", canvas.height);
        const svg = new XMLSerializer().serializeToString(root);
        const url = URL.createObjectURL(new Blob([svg], {type:"image/svg+xml"}));
        try {
          const img = new Image(); img.src = url;
          await img.decode();
          ctx.drawImage(img, 0, 0, canvas.width, canvas.height);
        } finally { URL.revokeObjectURL(url); }
      }
      const jpeg = await new Promise((ok,fail)=>canvas.toBlob(b=>b?ok(b):fail(Error("页面编码失败")), "image/jpeg", .96));
      const image = await pdf.embedJpg(await jpeg.arrayBuffer());
      const width = canvas.width * 72 / 300, height = canvas.height * 72 / 300;
      pdf.addPage([width,height]).drawImage(image, {x:0,y:0,width,height});
    }
    signal.throwIfAborted();
    return new Blob([await pdf.save()], {type:"application/pdf"});
  } finally { canvas.width = canvas.height = 1; }
}
