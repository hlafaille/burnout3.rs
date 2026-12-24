# Third-Party Notices — Burnout 3: Takedown Decompilation Project

This repository implements a **clean-room**, from-scratch static recompilation of
*Burnout 3: Takedown* (Criterion Games / EA) plus a portable RenderWare 3.6 shim,
in 100% Rust. This file records the project's non-redistribution and clean-room
policy (spec item **AG4**) and every third-party attribution.

## Clean-Room Policy (Spec AG4)

- **No leaked SDK or proprietary source.** No EA, Criterion, RenderWare SDK, or
  Xbox 360/XDK source files, headers, object code, or internal documentation may
  ever enter this repository. The `cargo xtask check-portability` gate rejects any
  source file containing proprietary markers (`EA Confidential`,
  `Proprietary and confidential`, `RenderWare(TM) Graphics SDK`).
- **Permitted references** are limited to:
  1. direct binary observation of legally owned copies of the game (the retail
     ISO is never committed, and tooling never reads it from CI or the repo tree);
  2. public hardware/kernel documentation maintained by open-source Xbox
     emulation efforts (`xemu` hardware docs, `nxdk` open Xbox SDK docs);
  3. the MIT-licensed `aap/librw` project (attribution below).
- **No redistribution:** `Burnout 3 - Takedown.iso`, `default.xbe`, extracted
  game assets, and generated XBE-derived Rust shards stay out of the repository
  via `.gitignore` (`*.iso`, `*.xbe`, `/generated/`, `/target/`).
- Every unimplemented RenderWare/Xbox boundary symbol dispatches through
  `DispatchMode::TrapStub` with a structured `TrapReport`; there are no silent
  stubs.

## Attribution — `aap/librw`

The RenderWare 3.6 API surface (class/RTTI names, function signatures, and
module structure) used as clean-room reference material for the `b3-rw-shim`
crate is documented by:

> **librw** — https://github.com/aap/librw
> Copyright (c) the librw contributors
> Released under the MIT License.

`librw` is used **only as a documentation/API-surface reference**; no code is
copied from it into this repository. Its reverse-engineered RenderWare 3.x/4.x
information guided symbol-name and struct-layout observations, which are
re-implemented independently in Rust.

### MIT License (librw)

```
MIT License

Copyright (c) the librw contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

*(Full MIT text: <https://opensource.org/licenses/MIT>; see
<https://github.com/aap/librw/blob/master/LICENSE> for the upstream file.)*

## Upstream runtime dependencies (registry crates)

All registry dependencies (`sdl3`, `naga`, `iced-x86`, `glam`, `bytemuck`,
`serde`, `serde_json`, `toml`, `thiserror`, `anyhow`, `bitflags`) are pulled from
crates.io under their published licenses and pinned in the root `Cargo.toml`
`[workspace.dependencies]` block; they are build-time/library dependencies, not
copied source.
