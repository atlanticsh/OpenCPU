// The browser's side of the OpenCPU JIT: modules compiled by
// opencpu-backend-wasm run on the browser's own WebAssembly engine.
//
// Every module imports the same state memory and function table, and the
// helpers are the OpenCPU module's own exports, so compiled code calls them
// Wasm to Wasm, without going through JavaScript.

// return_call_indirect, which compiled blocks use to jump to each other.
const TAIL_CALL_TEST = new Uint8Array([
  0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // header
  0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7f, // type () -> i32
  0x03, 0x02, 0x01, 0x00, // one function
  0x04, 0x04, 0x01, 0x70, 0x00, 0x00, // table funcref min 0
  0x0a, 0x09, 0x01, 0x07, 0x00, 0x41, 0x00, 0x13, 0x00, 0x00, 0x0b, // return_call_indirect
])

export class Jit {
  static supported() {
    return (
      typeof WebAssembly === 'object' && WebAssembly.validate(TAIL_CALL_TEST)
    )
  }

  constructor(exports, stateBytes) {
    this.memory = new WebAssembly.Memory({
      initial: Math.ceil(stateBytes / 65536),
    })
    this.table = new WebAssembly.Table({ element: 'anyfunc', initial: 0 })
    this.imports = {
      env: {
        state: this.memory,
        table: this.table,
        load: exports.ocpu_jit_load,
        faulted: exports.ocpu_jit_faulted,
        store: exports.ocpu_jit_store,
        float: exports.ocpu_jit_float,
        float_flags: exports.ocpu_jit_float_flags,
      },
    }
  }

  load(wasm, firstSlot, count) {
    const need = firstSlot + count
    if (this.table.length < need) this.table.grow(need - this.table.length)
    // Workers may compile synchronously, whatever the module's size.
    new WebAssembly.Instance(new WebAssembly.Module(wasm), this.imports)
  }

  grow(bytes) {
    const pages = Math.ceil(bytes / 65536) - this.memory.buffer.byteLength / 65536
    if (pages > 0) this.memory.grow(pages)
  }

  write(offset, data) {
    new Uint8Array(this.memory.buffer).set(data, offset)
  }

  read(offset, buf) {
    buf.set(new Uint8Array(this.memory.buffer, offset, buf.length))
  }

  call(slot, ctx) {
    return this.table.get(slot)(ctx)
  }
}
