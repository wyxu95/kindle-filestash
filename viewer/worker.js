const dec = new TextDecoder();

self.onmessage = async ({ data }) => {
  try {
    let mem = null;
    const imports = {
      env: {
        js_now_ms: () => Date.now(),
        js_fill_random: (ptr, len) => {
          const out = new Uint8Array(mem.buffer, ptr, len);
          for (let off = 0; off < len; off += 65536) {
            crypto.getRandomValues(out.subarray(off, Math.min(off + 65536, len)));
          }
        },
      },
    };
    const wasmUrl = new URL("/assets/kindle/kindle_wasm.wasm", self.location.href).href;
    const resp = await fetch(wasmUrl);
    if (!resp.ok) throw new Error("无法加载 Rust WASM 解码器 (" + resp.status + ")");
    const { instance } = await WebAssembly.instantiate(await resp.arrayBuffer(), imports);
    const exp = instance.exports;
    mem = exp.memory;

    const input = new Uint8Array(data);
    const ptr = exp.wasm_alloc(input.length);
    new Uint8Array(mem.buffer, ptr, input.length).set(input);
    let rc;
    try {
      rc = exp.decode_notebook(ptr, input.length);
    } finally {
      exp.wasm_dealloc(ptr, input.length);
    }
    if (rc !== 0) {
      const err = dec.decode(new Uint8Array(mem.buffer, exp.wasm_error_ptr(), exp.wasm_error_len()));
      throw new Error(err || "笔记解码失败");
    }
    const json = dec.decode(new Uint8Array(mem.buffer, exp.wasm_result_ptr(), exp.wasm_result_len()));
    self.postMessage({ pages: JSON.parse(json) });
  } catch (e) {
    self.postMessage({ error: String((e && e.message) || e).slice(-700) });
  }
};
