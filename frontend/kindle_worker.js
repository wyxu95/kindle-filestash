let wasmReady = null;
const enc = new TextEncoder();
const dec = new TextDecoder();

function initWasm(wasmUrl) {
  if (wasmReady) return wasmReady;
  wasmReady = (async () => {
    let mem = null;
    const imports = {
      env: {
        js_now_ms: () => Date.now(),
        js_fill_random: (ptr, len) => {
          const out = new Uint8Array(mem.buffer, ptr, len);
          // crypto.getRandomValues caps at 65536 bytes per call.
          for (let off = 0; off < len; off += 65536) {
            crypto.getRandomValues(out.subarray(off, Math.min(off + 65536, len)));
          }
        },
      },
    };
    const resp = await fetch(wasmUrl);
    if (!resp.ok) throw new Error("无法加载 Rust WASM 引擎 (" + resp.status + ")");
    const bytes = await resp.arrayBuffer();
    const { instance } = await WebAssembly.instantiate(bytes, imports);
    mem = instance.exports.memory;
    return instance.exports;
  })().catch((err) => {
    wasmReady = null;
    throw err;
  });
  return wasmReady;
}

function readResult(exports) {
  const ptr = exports.wasm_result_ptr();
  const len = exports.wasm_result_len();
  return new Uint8Array(exports.memory.buffer.slice(ptr, ptr + len));
}

function readError(exports) {
  const ptr = exports.wasm_error_ptr();
  const len = exports.wasm_error_len();
  return dec.decode(new Uint8Array(exports.memory.buffer, ptr, len)) || "WASM 处理失败";
}

self.onmessage = async ({ data }) => {
  const id = data && data.id;
  try {
    const wasmUrl = (data && data.wasmUrl) || new URL("./kindle_wasm.wasm", self.location.href).href;
    const exp = await initWasm(wasmUrl);
    const input = new Uint8Array(data.data);
    const dPtr = exp.wasm_alloc(input.length);
    new Uint8Array(exp.memory.buffer, dPtr, input.length).set(input);

    if (data.op === "convert_to_kfx") {
      const nameBytes = enc.encode(data.filename || "book.epub");
      const nPtr = exp.wasm_alloc(nameBytes.length);
      new Uint8Array(exp.memory.buffer, nPtr, nameBytes.length).set(nameBytes);
      let rc;
      try {
        rc = exp.convert_to_kfx(dPtr, input.length, nPtr, nameBytes.length);
      } finally {
        exp.wasm_dealloc(dPtr, input.length);
        exp.wasm_dealloc(nPtr, nameBytes.length);
      }
      if (rc !== 0) throw new Error(readError(exp));
      const out = readResult(exp);
      self.postMessage({ id, bytes: out.buffer }, [out.buffer]);
      return;
    }

    if (data.op === "decode_notebook") {
      let rc;
      try {
        rc = exp.decode_notebook(dPtr, input.length);
      } finally {
        exp.wasm_dealloc(dPtr, input.length);
      }
      if (rc !== 0) throw new Error(readError(exp));
      const json = dec.decode(readResult(exp));
      self.postMessage({ id, pages: JSON.parse(json) });
      return;
    }

    exp.wasm_dealloc(dPtr, input.length);
    throw new Error("未知操作: " + data.op);
  } catch (e) {
    self.postMessage({ id, error: String((e && e.message) || e).slice(-700) });
  }
};
