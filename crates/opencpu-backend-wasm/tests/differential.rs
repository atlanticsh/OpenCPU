//! Compiled blocks must behave exactly like the interpreter. Random RISC-V
//! code (loads and stores that often fault, atomics, floating point, CSRs,
//! compressed instructions) is lifted, compiled and run under wasmtime with
//! helpers over a test memory, and compared with the interpreter running
//! the same block from the same state: registers, memory and exit.
//!
//! `OPENCPU_JIT_CASES` sets the number of blocks (default 4000).

use opencpu_backend_wasm::*;
use opencpu_interp::{BlockExit, FlatMemory, Interpreter, Memory, RegFile};
use opencpu_ir::{Block, RegId};
use opencpu_lift_riscv::{REGS as RISCV_REGS, lift_block};
use wasmtime::{
    Caller, Config, Engine, Func, Linker, Memory as WasmMemory, MemoryType, Module, Ref, RefType,
    Store, Table, TableType, Val,
};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
}

const BASE: u64 = 0x10000;
const SIZE: usize = 0x4000;
const CODE: u64 = 0x80_0000;
const CTX: u32 = STATE_SIZE;

fn instruction(rng: &mut Rng, out: &mut Vec<u8>) {
    let r = rng.next();
    if r.is_multiple_of(4) {
        let h = (r >> 8) as u16;
        let h = if h & 3 == 3 { h & !1 } else { h };
        out.extend(h.to_le_bytes());
        return;
    }
    const MAJOR: [u32; 18] = [
        0x03, 0x13, 0x17, 0x1b, 0x23, 0x2f, 0x33, 0x37, 0x3b, 0x07, 0x27, 0x43, 0x47, 0x4b, 0x4f,
        0x53, 0x53, 0x73,
    ];
    let op = MAJOR[(r >> 8) as usize % MAJOR.len()];
    out.extend((((r >> 32) as u32 & !0x7f) | op).to_le_bytes());
}

fn random_block(rng: &mut Rng) -> Block {
    let mut code = Vec::new();
    for _ in 0..(1 + rng.next() % 24) {
        instruction(rng, &mut code);
    }
    lift_block(CODE, 64, |a| {
        let i = a.checked_sub(CODE)? as usize;
        Some(u16::from_le_bytes([*code.get(i)?, *code.get(i + 1)?]))
    })
}

fn random_state(rng: &mut Rng) -> (RegFile, FlatMemory) {
    let mut regs = RegFile::new(&RISCV_REGS);
    for i in 0..RISCV_REGS.len() as u16 {
        let r = rng.next();
        let value = if r.is_multiple_of(2) {
            BASE + (r >> 8) % SIZE as u64
        } else {
            rng.next()
        };
        regs.set(RegId(i), u128::from(value));
    }
    let mut mem = FlatMemory::new(BASE, SIZE);
    let bytes: Vec<u8> = (0..SIZE).map(|_| rng.next() as u8).collect();
    mem.write(BASE, &bytes).unwrap();
    (regs, mem)
}

/// The helpers' view of the guest.
struct Host {
    mem: FlatMemory,
    faulted: bool,
    flags: u32,
}

struct Jit {
    store: Store<Host>,
    state: WasmMemory,
    table: Table,
    linker: Linker<Host>,
    engine: Engine,
}

impl Jit {
    fn new() -> Jit {
        let mut config = Config::new();
        config.wasm_tail_call(true);
        let engine = Engine::new(&config).unwrap();
        let mut store = Store::new(
            &engine,
            Host {
                mem: FlatMemory::new(BASE, SIZE),
                faulted: false,
                flags: 0,
            },
        );
        let pages = (STATE_SIZE + CTX_SIZE).div_ceil(65536) as u64;
        let state =
            WasmMemory::new(&mut store, MemoryType::new(pages as u32, None).unwrap()).unwrap();
        let table = Table::new(
            &mut store,
            TableType::new(RefType::FUNCREF, 0, None).unwrap(),
            Ref::Func(None),
        )
        .unwrap();
        let mut linker = Linker::new(&engine);
        linker.define(&store, "env", "state", state).unwrap();
        linker.define(&store, "env", "table", table).unwrap();
        let load = Func::wrap(
            &mut store,
            |mut c: Caller<Host>, addr: i64, size: i32| -> i64 {
                let h = c.data_mut();
                match h.mem.load(addr as u64, size as usize) {
                    Ok(v) => {
                        h.faulted = false;
                        v as i64
                    }
                    Err(_) => {
                        h.faulted = true;
                        LOAD_FAULT
                    }
                }
            },
        );
        let faulted = Func::wrap(&mut store, |c: Caller<Host>| -> i32 {
            i32::from(c.data().faulted)
        });
        let store_fn = Func::wrap(
            &mut store,
            |mut c: Caller<Host>, addr: i64, size: i32, value: i64| -> i32 {
                let h = c.data_mut();
                i32::from(
                    h.mem
                        .store(addr as u64, size as usize, value as u64)
                        .is_err(),
                )
            },
        );
        let float = Func::wrap(
            &mut store,
            |mut c: Caller<Host>, op: i32, fmt: i32, a: i64, b: i64, cc: i64, rm: i32| -> i64 {
                let r = opencpu_interp::float::eval(
                    float_op(op as u32).unwrap(),
                    float_format(fmt as u32).unwrap(),
                    [a as u64 as u128, b as u64 as u128, cc as u64 as u128],
                    rm as u8,
                );
                c.data_mut().flags = (r >> 64) as u32;
                r as u64 as i64
            },
        );
        let flags = Func::wrap(&mut store, |c: Caller<Host>| -> i32 {
            c.data().flags as i32
        });
        for (h, f) in Helper::ALL
            .iter()
            .zip([load, faulted, store_fn, float, flags])
        {
            linker.define(&store, "env", h.name(), f).unwrap();
        }
        Jit {
            store,
            state,
            table,
            linker,
            engine,
        }
    }

    /// Compiles `blocks` into slots 0…, replacing earlier ones.
    fn load(&mut self, blocks: &[&Block]) {
        let wasm = compile(blocks, 0);
        let module = Module::new(&self.engine, &wasm).unwrap_or_else(|e| {
            panic!("invalid module: {e:?}\nfirst block:\n{}", blocks[0]);
        });
        let size = self.table.size(&self.store);
        if size < blocks.len() as u64 {
            self.table
                .grow(&mut self.store, blocks.len() as u64 - size, Ref::Func(None))
                .unwrap();
        }
        self.linker.instantiate(&mut self.store, &module).unwrap();
    }

    /// Runs slot `slot` from `regs` and `mem` with a budget of one block.
    fn run(&mut self, slot: u32, regs: &mut RegFile, mem: FlatMemory) -> (BlockExit, FlatMemory) {
        self.store.data_mut().mem = mem;
        let mut state = vec![0u8; STATE_SIZE as usize];
        state[..regs.bytes().len()].copy_from_slice(regs.bytes());
        state[BUDGET as usize..BUDGET as usize + 8].copy_from_slice(&1i64.to_le_bytes());
        self.state.write(&mut self.store, 0, &state).unwrap();
        // An empty lookup table: every jump exits.
        self.state
            .write(
                &mut self.store,
                CTX as usize,
                &vec![0xff; CTX_SIZE as usize],
            )
            .unwrap();
        let f = match self.table.get(&mut self.store, u64::from(slot)).unwrap() {
            Ref::Func(Some(f)) => f,
            _ => panic!("empty slot"),
        };
        let mut out = [Val::I32(0)];
        f.call(&mut self.store, &[Val::I32(CTX as i32)], &mut out)
            .unwrap();
        let code = ExitCode::from_u32(out[0].unwrap_i32() as u32).unwrap();
        let mut state = vec![0u8; STATE_SIZE as usize];
        self.state.read(&self.store, 0, &mut state).unwrap();
        for i in 0..RISCV_REGS.len() {
            let v = u64::from_le_bytes(state[i * 8..i * 8 + 8].try_into().unwrap());
            regs.set(RegId(i as u16), u128::from(v));
        }
        let word = |off: u32| {
            u64::from_le_bytes(state[off as usize..off as usize + 8].try_into().unwrap())
        };
        let info = u32::from_le_bytes(
            state[EXIT_INFO as usize..EXIT_INFO as usize + 4]
                .try_into()
                .unwrap(),
        );
        let exit = match code {
            ExitCode::Lookup => BlockExit::Jump(word(EXIT_PC)),
            ExitCode::Exit => BlockExit::Exit {
                reason: exit_reason(info).unwrap(),
                pc: word(EXIT_PC),
                next_pc: word(EXIT_NEXT),
            },
            ExitCode::Trap => BlockExit::Trap {
                kind: trap_kind(info).unwrap(),
                pc: word(EXIT_PC),
            },
            ExitCode::Fault => BlockExit::MemoryFault {
                pc: word(EXIT_PC),
                addr: word(EXIT_ADDR),
                write: info != 0,
            },
        };
        let mem = std::mem::replace(&mut self.store.data_mut().mem, FlatMemory::new(BASE, 0));
        (exit, mem)
    }
}

#[test]
fn compiled_blocks_behave_like_the_interpreter() {
    let cases: usize = std::env::var("OPENCPU_JIT_CASES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(4000);
    let mut rng = Rng(0x5eed_1234_abcd_0001);
    let mut jit = Jit::new();
    let mut compiled = 0;
    let batch = 200;
    let mut done = 0;
    while done < cases {
        // Half raw, half optimized blocks.
        let blocks: Vec<Block> = (0..batch)
            .map(|i| {
                let mut b = random_block(&mut rng);
                if i % 2 == 1 {
                    opencpu_opt::optimize(&mut b);
                }
                b
            })
            .filter(supported)
            .collect();
        let refs: Vec<&Block> = blocks.iter().collect();
        jit.load(&refs);
        for (slot, block) in blocks.iter().enumerate() {
            let (regs, mem) = random_state(&mut rng);
            let (mut r1, mut m1) = (regs.clone(), mem.clone());
            let e1 = Interpreter::new().run(block, &mut r1, &mut m1).unwrap();
            let mut r2 = regs;
            let (e2, m2) = jit.run(slot as u32, &mut r2, mem);
            if e1 != e2 || r1 != r2 || m1 != m2 {
                let diff: Vec<String> = (0..RISCV_REGS.len() as u16)
                    .filter(|&i| r1.get(RegId(i)) != r2.get(RegId(i)))
                    .map(|i| {
                        format!(
                            "{}: interp {:#x} jit {:#x}",
                            RISCV_REGS[i as usize].name,
                            r1.get(RegId(i)),
                            r2.get(RegId(i))
                        )
                    })
                    .collect();
                panic!(
                    "compiled block differs\nexit: interp {e1:?}, jit {e2:?}\nregisters: {diff:?}\nmemory equal: {}\n{block}",
                    m1 == m2
                );
            }
            compiled += 1;
        }
        done += batch;
    }
    // Almost every lifted block must be compilable.
    assert!(
        compiled * 10 >= cases * 9,
        "only {compiled} of {cases} compiled"
    );
}
