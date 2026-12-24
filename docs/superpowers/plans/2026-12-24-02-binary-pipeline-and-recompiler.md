# Binary Ingestion, Analyzer & Static Recompiler Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the pure-Rust XISO disc reader & runtime `D:\`/`T:\`/`Z:\` Virtual File System (`b3-xiso`), `XBEH` executable parser (`b3-xbe`), CFG & `RW36Active`/Xbox symbol classifier (`b3-analyze`), and 32-shard `iced-x86` static x86-to-Rust recompiler (`b3-recomp`).

**Architecture:** `b3-xiso` streams files directly from `Burnout 3 - Takedown.iso` without extracting gigabytes to disk; `b3-xbe` decodes sections, TLS, and the 147 `XBOXKRNL` thunks; `b3-analyze` recovers functions, jump tables, `D3D8LTCG` custom ABIs, `.csl` PowerPipe nodes, and the 67 `$Id:` `RW36Active` module spans into `SymbolManifest` TOML files; `b3-recomp` lifts `.text` x86 functions into 32 parallel-compilable Rust crates under gitignored `generated/lifted/`.

**Tech Stack:** Rust (`Edition 2024`), `iced-x86` (`1.21+`), `bytemuck`, `serde`, `toml`, `thiserror`.

**Spec:** `docs/superpowers/specs/2026-12-24-burnout3-rw-shim-design.md`

## Global Constraints

- **Zero OS-Specific APIs:** Pure `std::fs::File` + `Seek`/`Read` and `iced-x86`; pass `cargo xtask check-portability`.
- **ISO-Free Unit Tests:** Every crate in this plan MUST test against synthetic in-memory XISO/XBE/x86 fixtures so `cargo test --workspace` succeeds in CI without `Burnout 3 - Takedown.iso`.
- **Git-Clean Codegen:** Lifted XBE Rust crates are emitted exclusively under gitignored `generated/lifted/` and never committed.

## Review Focus

1. **XISO binary-tree directory padding (`0xFF` fill at sector boundaries) & case-insensitive Xbox paths:** Burnout 3 accesses `"d:\\Tracks\\Waterfr1.xmv"` and `"D:\\DATA\\DSSTDFX.BIN"` with mixed casing and backslashes, and XISO directory sectors pad unused tails with `0xFF` (`left = 0xFFFF`) (pinned in Task 1).
2. **XBE retail vs debug XOR keys:** Entry point and kernel thunk addresses are XOR-encoded (`0xA8FC57AB` / `0x5B6D40B6` on retail); parser must verify the decoded entry VA falls inside an executable section (pinned in Task 2).
3. **Indirect switch jump tables (`jmp dword ptr [table_va + eax*4]`):** Missing jump-table targets splits switch arms into orphaned dead blocks or runtime `UnmappedIndirectCall` traps (pinned in Task 3).
4. **x86 `CMP`/`SUB` flag clobbering across instructions & `REP MOVSD`/`STOSD` loop semantics:** Struct copies in MSVC XDK 5849 rely heavily on `rep movsd` / `rep stosb` respecting `ECX == 0` zero-trip and `DF` direction flag (pinned in Task 5).
5. **Sharded crate compile scaling:** Emitting >500 functions into one `.rs` module stalls `rustc` LLVM codegen; `b3-recomp` must shard functions across `b3-lifted-00..1f` and split intra-crate submodules cleanly (pinned in Task 6).

---

### Task 1: Pure-Rust XISO Reader & `D:\` / `T:\` / `Z:\` Virtual File System (`b3-xiso`)

**Files:**
- Create: `crates/b3-xiso/src/iso.rs`, `crates/b3-xiso/src/vfs.rs`
- Modify: `crates/b3-xiso/src/lib.rs`, `crates/b3-xiso/Cargo.toml`

**Interfaces:**
- Consumes: `std::io::{Read, Seek}`, `std::path::{Path, PathBuf}`
- Produces (`b3_xiso`):
  - `pub struct XisoEntry { pub path: String, pub start_sector: u32, pub size: u32, pub attributes: u8, pub is_dir: bool }`
  - `pub struct XisoReader<R: Read + Seek>` with `open(reader: R) -> Result<Self, XisoError>`, `entries(&self) -> &[XisoEntry]`, `find(&self, xbox_path: &str) -> Option<&XisoEntry>`, `read_range(&mut self, entry: &XisoEntry, offset: u64, buf: &mut [u8]) -> Result<usize, XisoError>`, `read_all(&mut self, xbox_path: &str) -> Result<Vec<u8>, XisoError>`
  - `pub struct VirtualFileSystem` (`Send + Sync`) mounting read-only `D:\` (backed by `XisoArchive` file path or local directory) plus writable host directories for `T:\` and `Z:\`, normalizing `\??\D:\foo/bar` and `\Device\CdRom0\foo\bar` case-insensitively.

- [ ] **Step 1: Write failing tests with a synthetic in-memory XISO image containing nested directories, `0xFF` sector padding, and mixed-case `D:\` / `\Device\CdRom0\` lookups**

```rust
#[test]
fn parses_xiso_tree_ignores_ff_padding_and_resolves_case_insensitive_xbox_paths() {
    let img = build_synthetic_xiso(&[
        ("default.xbe", b"XBEH_MOCK"),
        ("Tracks/Waterfr1.xmv", b"XMV_DATA"),
    ]);
    let mut xiso = XisoReader::open(std::io::Cursor::new(img)).unwrap();
    assert_eq!(xiso.entries().len(), 3); // 1 dir + 2 files
    assert_eq!(xiso.read_all(r"d:\TRACKS\waterfr1.xmv").unwrap(), b"XMV_DATA");
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-xiso`
Expected: FAIL.

- [ ] **Step 3: Implement `XisoReader` (superblock `@0x10000`, `MICROSOFT*XBOX*MEDIA`, `0x800` sectors, `left`/`right * 4` AVL tree walk) and `VirtualFileSystem`**

Guard against cycles (`visited` offset set) and `0xFFFF` padding records. For `VirtualFileSystem`, open independent `std::fs::File` handles (or `pread`-free mutexed seek+read pool) so concurrent Burnout 3 streaming threads read `D:\` safely without OS-specific `FileExt`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-xiso && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-xiso/
git commit -m "feat(xiso): implement pure-Rust XISO reader and D:/T:/Z: VirtualFileSystem"
```

---

### Task 2: `XBEH` Binary Parser & Kernel Ordinal Thunk Extractor (`b3-xbe`)

**Files:**
- Create: `crates/b3-xbe/src/header.rs`, `crates/b3-xbe/src/ordinals.rs`
- Modify: `crates/b3-xbe/src/lib.rs`, `crates/b3-xbe/Cargo.toml`

**Interfaces:**
- Consumes: `serde::Serialize`
- Produces (`b3_xbe`):
  - `pub struct XbeSection { pub name: String, pub flags: u32, pub vaddr: u32, pub vsize: u32, pub raw_addr: u32, pub raw_size: u32 }`
  - `pub struct XbeTls { pub data_start: u32, pub data_end: u32, pub index_va: u32, pub callback_va: u32, pub zero_fill_size: u32, pub characteristics: u32 }`
  - `pub struct KernelImport { pub thunk_slot_va: u32, pub ordinal: u16, pub name: &'static str }`
  - `pub struct XbeImage` with `parse(bytes: Vec<u8>) -> Result<Self, XbeError>`, `entry_point_va(&self) -> u32`, `sections(&self) -> &[XbeSection]`, `section_by_name(&self, name: &str) -> Option<&XbeSection>`, `va_to_offset(&self, va: u32) -> Option<usize>`, `slice_va(&self, va: u32, len: usize) -> Option<&[u8]>`, `kernel_imports(&self) -> &[KernelImport]`, `tls(&self) -> Option<&XbeTls>`, `title_id(&self) -> u32`, `title_name(&self) -> &str`
  - `b3_xbe::ordinals::xboxkrnl_ordinal_name(ordinal: u16) -> &'static str` (standard Xbox kernel ordinal table `1..=370`, e.g. `187 => "NtCreateFile"`, `219 => "NtReadFile"`, `255 => "PsCreateSystemThreadEx"`).

- [ ] **Step 1: Write failing test parsing a synthetic `XBEH` buffer with retail XOR keys (`0xA8FC57AB` / `0x5B6D40B6`), TLS header, and kernel thunks `0x8000_00BB` (ordinal 187)**

```rust
#[test]
fn decodes_retail_xbe_headers_sections_tls_and_kernel_ordinals() {
    let raw = build_synthetic_xbe(0x001D_2807, &[187, 219]);
    let xbe = XbeImage::parse(raw).unwrap();
    assert_eq!(xbe.entry_point_va(), 0x001D_2807);
    assert_eq!(xbe.kernel_imports()[0].ordinal, 187);
    assert_eq!(xbe.kernel_imports()[0].name, "NtCreateFile");
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-xbe`
Expected: FAIL.

- [ ] **Step 3: Implement `XbeImage::parse` and `xboxkrnl_ordinal_name` lookup table**

Validate `XBEH` magic, decode retail XOR keys (with debug-key fallback `0x94859D4B` / `0xEFB1F152` if retail entry falls outside executable sections), validate every section's raw range lies within `bytes.len()`, and decode the null-terminated `0x8000_0000 | ordinal` thunk array.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-xbe && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-xbe/
git commit -m "feat(xbe): implement XBEH parser, TLS extractor, and Xbox kernel ordinal table"
```

---

### Task 3: `iced-x86` Function Boundary, CFG & Jump-Table Analyzer (`b3-analyze::cfg`)

**Files:**
- Create: `crates/b3-analyze/src/cfg.rs`, `crates/b3-analyze/src/jumptable.rs`
- Modify: `crates/b3-analyze/src/lib.rs`, `crates/b3-analyze/Cargo.toml`

**Interfaces:**
- Consumes: `b3_xbe::XbeImage`, `iced_x86::{Decoder, DecoderOptions, FlowControl, Instruction, Mnemonic, OpKind, Register}`
- Produces (`b3_analyze::cfg`):
  - `pub struct BasicBlock { pub start_va: u32, pub end_va: u32, pub successors: Vec<u32> }`
  - `pub struct DiscoveredFunction { pub entry_va: u32, pub end_va: u32, pub section: String, pub blocks: Vec<BasicBlock>, pub direct_calls: Vec<u32>, pub jump_tables: Vec<JumpTable>, pub reg_inputs_before_write: u8 }`
  - `pub struct JumpTable { pub jmp_insn_va: u32, pub table_va: u32, pub targets: Vec<u32> }`
  - `pub fn analyze_executable_sections(xbe: &XbeImage) -> Vec<DiscoveredFunction>`

- [ ] **Step 1: Write failing test with assembled x86 bytes containing a `call rel32`, a bounded 4-way switch `cmp eax, 3; ja default; jmp dword ptr [eax*4 + table_va]`, and an LTCG register-arg read of `ecx`/`edx` before write**

```rust
#[test]
fn recovers_cfg_blocks_switch_jump_table_and_unwritten_reg_inputs() {
    let xbe = build_xbe_with_switch_and_fastcall();
    let funcs = analyze_executable_sections(&xbe);
    let sw = funcs.iter().find(|f| !f.jump_tables.is_empty()).unwrap();
    assert_eq!(sw.jump_tables[0].targets.len(), 4);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-analyze cfg`
Expected: FAIL.

- [ ] **Step 3: Implement recursive sweep + pointer-table seeding + backward slice jump-table solver**

Seed entry VAs from `xbe.entry_point_va()`, all `E8` relative `CALL` targets, `.rdata`/`.data` aligned 32-bit pointers into executable sections (vtables and callback tables), and post-`CC`/`90`-padding `55 8B EC` prologues. Backward-slice `cmp reg, imm` + `ja/jae` before indexed `jmp [table + reg*4]` to bound jump-table entries cleanly.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-analyze`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-analyze/
git commit -m "feat(analyze): implement x86 function discovery, CFG builder, and jump-table solver"
```

---

### Task 4: `RW36Active` Module Span, `.csl` PowerPipe Node & Xbox Section Classifier (`b3-analyze::classify`)

**Files:**
- Create: `crates/b3-analyze/src/classify.rs`
- Modify: `crates/b3-analyze/src/lib.rs`

**Interfaces:**
- Consumes: `b3_xbe::XbeImage`, `crate::cfg::DiscoveredFunction`, `b3_runtime::symbols::{SymbolDef, SymbolManifest, DefaultMode, Abi}`
- Produces (`b3_analyze::classify`):
  - `pub struct AnalysisReport { pub manifest: SymbolManifest, pub rw_modules: Vec<RwModuleSpan>, pub inline_pushbuffer_sites: Vec<u32> }`
  - `pub struct RwModuleSpan { pub rcs_id_path: String, pub module_key: String, pub is_xbox_driver: bool, pub candidate_functions: Vec<u32> }`
  - `pub fn build_symbol_manifest(xbe: &XbeImage, funcs: &[DiscoveredFunction]) -> AnalysisReport`

- [ ] **Step 1: Write failing test verifying classification of `D3D`/`DSOUND`/`XPP`/`XMV` section entry points, `.csl` `RxNodeDefinition` structs, `0x000417fc` pushbuffer sites, and `$Id: //RenderWare/RW36Active/...$` tags**

```rust
#[test]
fn classifies_xbox_sections_csl_nodes_and_rw36_driver_vs_portable_modules() {
    let xbe = build_xbe_with_rw_tags_and_csl_node();
    let funcs = analyze_executable_sections(&xbe);
    let report = build_symbol_manifest(&xbe, &funcs);
    assert!(report.manifest.by_key("rw::pipe_xbox::XboxAtomicAllInOne::node_body").is_some());
    assert!(report.rw_modules.iter().any(|m| m.module_key == "rw::driver_xbox::xbraster" && m.is_xbox_driver));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-analyze classify`
Expected: FAIL.

- [ ] **Step 3: Implement `build_symbol_manifest` in `crates/b3-analyze/src/classify.rs`**

1. Emit `xboxkrnl::ordinal_<N>` (`DefaultMode::TrapStub`) for all kernel imports; mark `XONLINE`/`XNET` functions `DefaultMode::IntentionalStub`.
2. Emit `d3d8::sub_<VA>`, `dsound::sub_<VA>`, `xpp::sub_<VA>`, and `xmv::sub_<VA>` (`DefaultMode::TrapStub`) for every unique target called from `.text` into those sections.
3. Locate `"ImmInstance.csl"`, `"XboxSubmitNoLight.csl"`, `"XboxAtomicAllInOne.csl"`, and `"XboxWorldSectorAllInOne.csl"` string VAs, find their referencing `RxNodeDefinition` structs in `.rdata`/`.data`, and emit named `DefaultMode::TrapStub` symbols for their `RxNodeMethods` callbacks (`nodeBody`, `nodeInit`, `nodeTerm`, `pipelineNodeInit`, `pipelineNodeTerm`).
4. Extract all `$Id: //RenderWare/RW36Active/rwsdk/...$` tags, classify `driver/xbox/*`, `os/xbox/*`, and `**/xbox/*` as `is_xbox_driver = true` (`DefaultMode::TrapStub`) and the remaining ~50 portable RW modules as `DefaultMode::Recompiled` (ready to be flipped to `TrapStub` in Phase 6 via `xtask flip-rw-module`).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p b3-analyze`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-analyze/
git commit -m "feat(analyze): classify Xbox middleware, PowerPipe .csl nodes, and 67 RW36Active modules"
```

---

### Task 5: x86-to-Rust Instruction Lifter (`b3-recomp::lifter`)

**Files:**
- Create: `crates/b3-recomp/src/lifter.rs`, `crates/b3-recomp/src/fpu_sse.rs`
- Modify: `crates/b3-recomp/src/lib.rs`, `crates/b3-recomp/Cargo.toml`

**Interfaces:**
- Consumes: `iced_x86`, `b3_analyze::cfg::DiscoveredFunction`, `b3_runtime::{CpuContext, GuestMemory, DispatchTable, ExecTrap}`
- Produces (`b3_recomp`):
  - `pub fn lift_function_to_rust(func: &DiscoveredFunction, code_bytes: &[u8]) -> Result<String, RecompError>`
  - Generated function signature: `pub fn sub_XXXXXXXX(ctx: &mut CpuContext, mem: &GuestMemory, dispatch: &DispatchTable) -> Result<(), ExecTrap>`

- [ ] **Step 1: Write failing conformance tests lifting and executing real x86 machine-code snippets (Fibonacci loop, `rep movsd` struct copy, `fs:[0x28]` TLS load, x87 `fld`/`fmul`/`fstp`, SSE1 `addps`/`mulps`, and indirect `call ecx`)**

Compile lifted Rust source strings in an integration test (`crates/b3-recomp/tests/isa_conformance.rs`) or test harness against `b3_runtime` and assert exact `ctx.eax`, `ctx.esp`, `ctx.xmm[0]`, and `GuestMemory` outputs:

```rust
#[test]
fn lifts_branches_rep_movsd_x87_and_sse1_accurately() {
    // Assemble iterative sum(1..=10) == 55, rep movsd of 16 bytes, and SSE1 addps of two vec4s;
    // verify generated Rust compiles with rustc and produces exact register/RAM state.
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-recomp`
Expected: FAIL.

- [ ] **Step 3: Implement `lift_function_to_rust` & `fpu_sse` lowering**

Emit each function as `let mut pc: u32 = ENTRY_VA; loop { match pc { ... } }` over its `BasicBlock`s. Lower Pentium III x86 instructions cleanly:
- Integer ALU, `imul`/`idiv`/`mul`/`div`, shifts (`shl`/`shr`/`sar`/`shld`/`shrd`), bit scans (`bsf`/`bsr`), `cmovcc`, `setcc`, `push`/`pop`/`pushad`/`popad`/`leave`.
- String ops (`rep movs*`, `rep stos*`, `repz cmps*`/`scas*`) honoring `ctx.df` and `ctx.ecx == 0`.
- Segment override `Register::FS` → `ctx.read_fs_*` / `ctx.write_fs_*`.
- `CALL` pushes return VA onto guest stack and calls `dispatch.call(ctx, mem, target_va)?`, then resumes at `pc = ctx.eip` (supporting `longjmp` / SEH or tail-call returns!). `RET` / `RET imm16` pops `ctx.eip` (`+ imm16`) and returns `Ok(())`.
- x87 (`fld*`, `fst*`, `fadd*`, `fsub*`, `fmul*`, `fdiv*`, `fchs`, `fabs`, `fsqrt`, `fsin`, `fcos`, `fpatan`, `fcom*`/`fnstsw`, `fistp`, `fldcw`) and SSE1 (`movaps`/`movups`/`movss`/`movlps`/`movhps`, `addps`/`subps`/`mulps`/`divps`/`rcpps`/`rsqrtps`/`maxps`/`minps`, `shufps`/`unpck*`, `cmpps`/`ucomiss`, `cvtsi2ss`/`cvttss2si`).
- Unhandled rare opcode → emits `return Err(ExecTrap::UnimplementedInstruction { va, mnemonic })` rather than failing codegen!

- [ ] **Step 4: Run conformance tests to verify generated Rust compiles and passes**

Run: `cargo test -p b3-recomp && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-recomp/
git commit -m "feat(recomp): implement iced-x86 static lifter for integer, string, FS, x87, and SSE1 ops"
```

---

### Task 6: 32-Shard Crate Emitter & `cargo xtask` (`extract`, `analyze`, `codegen`) (`b3-recomp::shard_gen`, `xtask`)

**Files:**
- Create: `crates/b3-recomp/src/shard_gen.rs`
- Modify: `crates/b3-recomp/src/lib.rs`, `xtask/Cargo.toml`, `xtask/src/main.rs`

**Interfaces:**
- Consumes: `b3_xiso::XisoReader`, `b3_xbe::XbeImage`, `b3_analyze::{analyze_executable_sections, build_symbol_manifest}`, `b3_recomp::lift_function_to_rust`
- Produces:
  - `b3_recomp::shard_gen::emit_sharded_workspace(out_dir: &Path, xbe: &XbeImage, funcs: &[DiscoveredFunction], shard_count: usize) -> Result<(), RecompError>` (default `shard_count = 32`, writing `b3-lifted-00..1f` + `b3-lifted-index` with `pub fn register_all(table: &mut DispatchTable)`)
  - `cargo xtask analyze --iso <path>` → writes `generated/symbols/manifest.toml` + `generated/symbols/summary.json`
  - `cargo xtask codegen --iso <path>` → writes `generated/lifted/` and verifies `cargo check --manifest-path generated/lifted/Cargo.toml`

- [ ] **Step 1: Write failing test emitting a 4-shard mini-workspace from a synthetic 8-function `XbeImage` and verifying `register_all` binds all 8 VAs**

```rust
#[test]
fn emits_sharded_lifted_crates_and_index_registration() {
    let tmp = std::env::temp_dir().join("b3_shard_test");
    let _ = std::fs::remove_dir_all(&tmp);
    let (xbe, funcs) = build_synthetic_8_fn_xbe();
    emit_sharded_workspace(&tmp, &xbe, &funcs, 4).unwrap();
    assert!(tmp.join("b3-lifted-00/src/lib.rs").exists());
    assert!(tmp.join("b3-lifted-index/src/lib.rs").exists());
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p b3-recomp shard_gen`
Expected: FAIL.

- [ ] **Step 3: Implement `emit_sharded_workspace` and wire `xtask analyze` + `xtask codegen`**

Partition sorted functions evenly across `0..shard_count` crates (splitting each shard internally into submodules of at most 64 functions per `.rs` file for fast parallel `rustc` compilation). Wire `xtask analyze` and `xtask codegen` subcommands in `xtask/src/main.rs`.

- [ ] **Step 4: Run unit tests (and if `"Burnout 3 - Takedown.iso"` exists locally, smoke-test `cargo xtask analyze --iso "Burnout 3 - Takedown.iso"`)**

Run: `cargo test --workspace && cargo xtask check-portability`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/b3-recomp/ xtask/
git commit -m "feat(recomp,xtask): add 32-shard lifted crate generator and xtask analyze/codegen CLI"
```
