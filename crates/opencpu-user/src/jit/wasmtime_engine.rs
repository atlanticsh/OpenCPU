//! A [`JitEngine`] on wasmtime, which compiles the modules to native code
//! with Cranelift: the JIT outside the browser (the CLI, tests).

use opencpu_backend_wasm as backend;
use wasmtime::{
    Caller, Config, Engine, Func, Linker, Memory, MemoryType, Module, Ref, RefType, Store, Table,
    TableType, TypedFunc,
};

use super::JitEngine;
use crate::memory::GuestMemory;

/// What the helpers see while compiled code runs.
struct Host {
    /// The guest memory, swapped in for the duration of a call.
    mem: GuestMemory,
    faulted: bool,
    flags: i32,
}

/// The wasmtime engine.
pub struct WasmtimeJit {
    engine: Engine,
    store: Store<Host>,
    linker: Linker<Host>,
    state: Memory,
    table: Table,
    /// The function of each slot, once looked up.
    funcs: Vec<Option<TypedFunc<i32, i32>>>,
    next_context: u32,
    free_contexts: Vec<u32>,
}

const PAGE: u64 = 65536;

impl WasmtimeJit {
    pub fn new() -> Result<WasmtimeJit, String> {
        let mut config = Config::new();
        config.wasm_tail_call(true);
        let engine = Engine::new(&config).map_err(|e| e.to_string())?;
        let (store, linker, state, table) = instance_parts(&engine)?;
        Ok(WasmtimeJit {
            engine,
            store,
            linker,
            state,
            table,
            funcs: Vec::new(),
            next_context: backend::STATE_SIZE,
            free_contexts: Vec::new(),
        })
    }
}

/// A store with the state memory, the table and the helpers, and a linker
/// that gives them to modules.
fn instance_parts(engine: &Engine) -> Result<(Store<Host>, Linker<Host>, Memory, Table), String> {
    let err = |e: wasmtime::Error| e.to_string();
    let mut store = Store::new(
        engine,
        Host {
            mem: GuestMemory::new(),
            faulted: false,
            flags: 0,
        },
    );
    let pages = u64::from(backend::STATE_SIZE).div_ceil(PAGE) as u32;
    let state = Memory::new(&mut store, MemoryType::new(pages, None).map_err(err)?).map_err(err)?;
    let table = Table::new(
        &mut store,
        TableType::new(RefType::FUNCREF, 0, None).map_err(err)?,
        Ref::Func(None),
    )
    .map_err(err)?;
    let mut linker = Linker::new(engine);
    linker.define(&store, "env", "state", state).map_err(err)?;
    linker.define(&store, "env", "table", table).map_err(err)?;
    let load = Func::wrap(&mut store, |mut c: Caller<Host>, addr: i64, size: i32| {
        let h = c.data_mut();
        let (v, faulted) = super::load(&mut h.mem, addr, size);
        h.faulted = faulted;
        v
    });
    let faulted = Func::wrap(&mut store, |c: Caller<Host>| i32::from(c.data().faulted));
    let store_fn = Func::wrap(
        &mut store,
        |mut c: Caller<Host>, addr: i64, size: i32, value: i64| {
            super::store(&mut c.data_mut().mem, addr, size, value)
        },
    );
    let float = Func::wrap(
        &mut store,
        |mut c: Caller<Host>, op: i32, fmt: i32, a: i64, b: i64, cc: i64, rm: i32| {
            let (v, flags) = super::float(op, fmt, a, b, cc, rm);
            c.data_mut().flags = flags;
            v
        },
    );
    let flags = Func::wrap(&mut store, |c: Caller<Host>| c.data().flags);
    for (h, f) in backend::Helper::ALL
        .iter()
        .zip([load, faulted, store_fn, float, flags])
    {
        linker.define(&store, "env", h.name(), f).map_err(err)?;
    }
    Ok((store, linker, state, table))
}

impl JitEngine for WasmtimeJit {
    fn load(&mut self, wasm: &[u8], first_slot: u32, count: u32) -> Result<(), String> {
        let module = Module::new(&self.engine, wasm).map_err(|e| e.to_string())?;
        let need = u64::from(first_slot + count);
        let size = self.table.size(&self.store);
        if size < need {
            self.table
                .grow(&mut self.store, need - size, Ref::Func(None))
                .map_err(|e| e.to_string())?;
        }
        self.linker
            .instantiate(&mut self.store, &module)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn new_context(&mut self) -> u32 {
        let ctx = self.free_contexts.pop().unwrap_or_else(|| {
            let ctx = self.next_context;
            self.next_context += backend::CTX_SIZE;
            let need = u64::from(self.next_context).div_ceil(PAGE);
            let have = self.state.size(&self.store);
            if need > have {
                self.state
                    .grow(&mut self.store, need - have)
                    .expect("room for another JIT context");
            }
            ctx
        });
        let empty = vec![0xff; backend::CTX_SIZE as usize];
        self.write_state(ctx, &empty);
        ctx
    }

    fn free_context(&mut self, ctx: u32) {
        self.free_contexts.push(ctx);
    }

    fn reset(&mut self) {
        // Dropping the store frees every instance and its code.
        let (store, linker, state, table) =
            instance_parts(&self.engine).expect("a store like the first one");
        self.store = store;
        self.linker = linker;
        self.state = state;
        self.table = table;
        self.funcs.clear();
        self.next_context = backend::STATE_SIZE;
        self.free_contexts.clear();
    }

    fn write_state(&mut self, offset: u32, data: &[u8]) {
        self.state
            .write(&mut self.store, offset as usize, data)
            .expect("inside the state memory");
    }

    fn read_state(&mut self, offset: u32, buf: &mut [u8]) {
        self.state
            .read(&self.store, offset as usize, buf)
            .expect("inside the state memory");
    }

    fn call(&mut self, slot: u32, ctx: u32, mem: &mut GuestMemory) -> u32 {
        let i = slot as usize;
        if self.funcs.len() <= i {
            self.funcs.resize(i + 1, None);
        }
        let f = match &self.funcs[i] {
            Some(f) => f.clone(),
            None => {
                let Some(Ref::Func(Some(func))) = self.table.get(&mut self.store, u64::from(slot))
                else {
                    panic!("JIT slot {slot} is empty");
                };
                let f = func
                    .typed::<i32, i32>(&self.store)
                    .expect("a block function");
                self.funcs[i] = Some(f.clone());
                f
            }
        };
        std::mem::swap(mem, &mut self.store.data_mut().mem);
        let result = f.call(&mut self.store, ctx as i32);
        std::mem::swap(mem, &mut self.store.data_mut().mem);
        match result {
            Ok(code) => code as u32,
            Err(e) => panic!("compiled guest code trapped (a backend bug): {e:?}"),
        }
    }
}
