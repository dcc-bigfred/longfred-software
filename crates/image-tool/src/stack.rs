//! Static stack depth of an application ELF (`docs/plans/v1b/mem-optimizations.md`
//! §2.6, S2) — the stack gate of `scripts/check-lpc55-size.sh`.
//!
//! Method (a lower bound of the real need, not a measurement):
//!
//! - frame of a function = sum of everything that lowers `SP` in its code:
//!   `push` / `push.w` / `str.w rX, [sp, #-n]!` / `vpush` / `sub sp, #n` /
//!   `sub.w` / `subw sp, sp, #n`;
//! - edges = direct calls `bl` and branches (`b`, `b.w`, conditional) that
//!   leave the function — tail calls count as nested (conservative); calls
//!   through lld thunks (`__Thumbv7ABSLongThunk_<target>`, driver overlay)
//!   go to the thunk's target;
//! - literal pools and jump tables (`$d` mapping symbols) are skipped;
//! - **not** seen: indirect calls (`blx rX`: vtables, the executor polling a
//!   task, interrupt entry), recursion (cut, reported). The gate adds a
//!   margin and a reserve for interrupts for that ([`required`]).
//!
//! Depth of a function = its frame + the deepest callee. The report lists
//! the deepest chains of the functions nobody calls directly (task polls,
//! handlers, `main`).

use std::collections::HashMap;

use object::read::elf::ElfFile32;
use object::{Object, ObjectSection, ObjectSymbol, SectionFlags, SymbolKind, elf};

use crate::ToolError;

/// Margin over the deepest chain, percent (indirect calls, estimate).
pub const MARGIN_PERCENT: u64 = 20;
/// Reserve for exception / interrupt frames on top (bytes).
pub const IRQ_RESERVE: u64 = 4096;

/// Stack the gate requires for a deepest direct chain of `deepest` bytes.
#[must_use]
pub const fn required(deepest: u64) -> u64 {
    deepest + deepest * MARGIN_PERCENT / 100 + IRQ_RESERVE
}

/// What one function does to the stack and what it calls directly.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Body {
    /// Bytes the function lowers `SP` by (sum over its code).
    pub frame: u64,
    /// Targets of direct calls and of branches leaving the function.
    pub calls: Vec<u64>,
}

fn sext(v: u32, bits: u32) -> i64 {
    let shift = 32 - bits;
    i64::from((v << shift).cast_signed() >> shift)
}

/// `ThumbExpandImm` (modified immediate of 32-bit data-processing).
fn thumb_expand_imm(imm12: u32) -> u32 {
    let imm8 = imm12 & 0xFF;
    if imm12 >> 10 == 0 {
        match (imm12 >> 8) & 3 {
            0 => imm8,
            1 => imm8 << 16 | imm8,
            2 => imm8 << 24 | imm8 << 8,
            _ => imm8 * 0x0101_0101,
        }
    } else {
        (0x80 | (imm12 & 0x7F)).rotate_right(imm12 >> 7)
    }
}

/// Decode the Thumb-2 code of one function (`code` at `start`): its frame
/// and outgoing calls. `is_data(addr)` marks literal pools to skip.
#[must_use]
pub fn scan(code: &[u8], start: u64, is_data: impl Fn(u64) -> bool) -> Body {
    let end = start + code.len() as u64;
    let hw = |a: u64| -> Option<u32> {
        let o = usize::try_from(a - start).ok()?;
        Some(u32::from(u16::from_le_bytes([
            *code.get(o)?,
            *code.get(o + 1)?,
        ])))
    };
    let mut body = Body::default();
    let out = |t: i64, body: &mut Body| {
        if let Ok(t) = u64::try_from(t)
            && !(start..end).contains(&t)
        {
            body.calls.push(t);
        }
    };
    let mut pc = start;
    while pc + 2 <= end {
        if is_data(pc) {
            pc += 2;
            continue;
        }
        let Some(h1) = hw(pc) else { break };
        let here = i64::try_from(pc).unwrap_or(0) + 4;
        if !matches!(h1 >> 11, 0b11101..=0b11111) {
            // 16-bit
            if h1 & 0xFE00 == 0xB400 {
                body.frame += 4 * u64::from((h1 & 0x1FF).count_ones());
            } else if h1 & 0xFF80 == 0xB080 {
                body.frame += 4 * u64::from(h1 & 0x7F);
            } else if h1 & 0xF800 == 0xE000 {
                out(here + sext((h1 & 0x7FF) << 1, 12), &mut body);
            } else if h1 & 0xF000 == 0xD000 && (h1 >> 9) & 7 != 7 {
                out(here + sext((h1 & 0xFF) << 1, 9), &mut body);
            }
            pc += 2;
            continue;
        }
        let Some(h2) = hw(pc + 2) else { break };
        if h1 == 0xE92D {
            // push.w {list}
            body.frame += 4 * u64::from((h2 & 0x5FFF).count_ones());
        } else if h1 == 0xF84D && h2 & 0x0F00 == 0x0D00 {
            // str.w rX, [sp, #-n]!
            body.frame += u64::from(h2 & 0xFF);
        } else if h1 & 0xFFBF == 0xED2D && h2 & 0x0E00 == 0x0A00 {
            // vpush {sN-sM / dN-dM}: imm8 words
            body.frame += 4 * u64::from(h2 & 0xFF);
        } else if h1 & 0xFBEF == 0xF1AD && h2 & 0x8F00 == 0x0D00 {
            // sub.w sp, sp, #const
            let imm12 = ((h1 >> 10) & 1) << 11 | ((h2 >> 12) & 7) << 8 | (h2 & 0xFF);
            body.frame += u64::from(thumb_expand_imm(imm12));
        } else if h1 & 0xFBFF == 0xF2AD && h2 & 0x8F00 == 0x0D00 {
            // subw sp, sp, #imm12
            body.frame += u64::from(((h1 >> 10) & 1) << 11 | ((h2 >> 12) & 7) << 8 | (h2 & 0xFF));
        } else if h1 & 0xF800 == 0xF000 && h2 & 0x8000 == 0x8000 {
            let s = (h1 >> 10) & 1;
            let (j1, j2) = ((h2 >> 13) & 1, (h2 >> 11) & 1);
            if h2 & 0x5000 == 0x5000 || h2 & 0x5000 == 0x1000 {
                // bl / b.w (T4)
                let i1 = !(j1 ^ s) & 1;
                let i2 = !(j2 ^ s) & 1;
                let imm = s << 24 | i1 << 23 | i2 << 22 | (h1 & 0x3FF) << 12 | (h2 & 0x7FF) << 1;
                let t = here + sext(imm, 25);
                if h2 & 0x4000 != 0 {
                    if let Ok(t) = u64::try_from(t)
                        && t != start
                    {
                        body.calls.push(t);
                    }
                } else {
                    out(t, &mut body);
                }
            } else if h2 & 0x5000 == 0 && (h1 >> 7) & 7 != 7 {
                // b<c>.w (T3)
                let imm = s << 20 | j2 << 19 | j1 << 18 | (h1 & 0x3F) << 12 | (h2 & 0x7FF) << 1;
                out(here + sext(imm, 21), &mut body);
            }
        }
        pc += 4;
    }
    body
}

/// One function in a chain.
#[derive(Debug, PartialEq, Eq)]
pub struct Frame {
    /// Demangled name.
    pub name: String,
    /// Its own frame (bytes).
    pub frame: u64,
}

/// The deepest direct chain from one entry point.
#[derive(Debug, PartialEq, Eq)]
pub struct Chain {
    /// Sum of the frames.
    pub depth: u64,
    /// Entry point first.
    pub frames: Vec<Frame>,
}

/// Result of [`analyse`].
#[derive(Debug)]
pub struct Report {
    /// Deepest chains of the entry points, deepest first.
    pub chains: Vec<Chain>,
    /// RAM left for the stack: `_stack_start − _stack_end`.
    pub stack: u64,
    /// Functions on a recursion cycle (cut at the back edge).
    pub recursive: Vec<String>,
}

impl Report {
    /// The deepest chain (0 without code).
    #[must_use]
    pub fn deepest(&self) -> u64 {
        self.chains.first().map_or(0, |c| c.depth)
    }
}

struct Func {
    addr: u64,
    name: String,
    body: Body,
}

#[derive(Clone, Copy)]
enum State {
    New,
    Active,
    Done(u64, Option<usize>),
}

struct Graph {
    funcs: Vec<Func>,
    /// Callee indices per function.
    edges: Vec<Vec<usize>>,
    state: Vec<State>,
    recursive: Vec<usize>,
}

impl Graph {
    fn depth(&mut self, i: usize) -> u64 {
        match self.state[i] {
            State::Done(d, _) => return d,
            State::Active => {
                self.recursive.push(i);
                return 0;
            }
            State::New => {}
        }
        self.state[i] = State::Active;
        let mut best = (0, None);
        for k in 0..self.edges[i].len() {
            let c = self.edges[i][k];
            let d = self.depth(c);
            if d > best.0 || best.1.is_none() {
                best = (d, Some(c));
            }
        }
        let d = self.funcs[i].body.frame + best.0;
        self.state[i] = State::Done(d, best.1);
        d
    }

    fn chain(&self, mut i: usize) -> Chain {
        let mut frames = Vec::new();
        let depth = match self.state[i] {
            State::Done(d, _) => d,
            _ => 0,
        };
        let mut seen = Vec::new();
        loop {
            frames.push(Frame {
                name: demangle(&self.funcs[i].name),
                frame: self.funcs[i].body.frame,
            });
            seen.push(i);
            match self.state[i] {
                State::Done(_, Some(n)) if !seen.contains(&n) => i = n,
                _ => break,
            }
        }
        Chain { depth, frames }
    }
}

fn demangle(s: &str) -> String {
    format!("{:#}", rustc_demangle::demangle(s))
}

/// Prefix of lld's range-extension thunks; the target's name follows.
fn thunk_target(name: &str) -> Option<&str> {
    let at = name.find("Thunk_")?;
    name.starts_with("__").then(|| &name[at + "Thunk_".len()..])
}

/// `(start, size, index into the functions)`.
type Span = (u64, u64, usize);

/// A sized Thumb function of an ELF: name, address, code and what
/// [`scan`] found in it.
pub(crate) struct Code<'a> {
    pub(crate) name: String,
    pub(crate) addr: u64,
    /// Symbol size (the code may be cut at the end of its section).
    pub(crate) size: u64,
    pub(crate) bytes: &'a [u8],
    pub(crate) body: Body,
}

/// The sized Thumb functions of `f` (one per address), by address.
pub(crate) fn bodies<'a>(
    f: &ElfFile32<'a, object::LittleEndian>,
) -> Result<Vec<Code<'a>>, ToolError> {
    // Mapping symbols: `$d` data (literal pools), `$t` Thumb code.
    let mut maps: Vec<(u64, bool)> = f
        .symbols()
        .filter_map(|s| {
            let n = s.name().ok()?;
            let data = n == "$d" || n.starts_with("$d.");
            let code = n == "$t" || n.starts_with("$t.");
            (data || code).then_some((s.address(), data))
        })
        .collect();
    maps.sort_unstable();
    let is_data = |a: u64| {
        let i = maps.partition_point(|m| m.0 <= a);
        i > 0 && maps[i - 1].1
    };
    let code_secs: Vec<_> = f
        .sections()
        .filter(|s| {
            matches!(s.flags(), SectionFlags::Elf { sh_flags }
                if sh_flags & u64::from(elf::SHF_EXECINSTR) != 0)
        })
        .filter_map(|s| Some((s.address(), s.data().ok()?)))
        .collect();
    let mut syms: Vec<_> = f
        .symbols()
        .filter(|s| s.kind() == SymbolKind::Text && s.size() > 0)
        .filter_map(|s| Some((s.address() & !1, s.size(), s.name().ok()?.to_owned())))
        .collect();
    syms.sort_unstable();
    syms.dedup_by_key(|s| s.0);
    let mut out = Vec::new();
    for (addr, size, name) in syms {
        let Some((base, data)) = code_secs
            .iter()
            .find(|(b, d)| (*b..*b + d.len() as u64).contains(&addr))
        else {
            continue;
        };
        let off = usize::try_from(addr - base).map_err(|_| ToolError::Elf)?;
        let len = usize::try_from(size).map_err(|_| ToolError::Elf)?;
        let code = data.get(off..(off + len).min(data.len())).unwrap_or(&[]);
        out.push(Code {
            name,
            addr,
            size,
            bytes: code,
            body: scan(code, addr, is_data),
        });
    }
    Ok(out)
}

/// The sized Thumb functions of `f`, with their bodies, and an address
/// index `(start, size, index into the functions)` sorted by start.
fn functions(f: &ElfFile32<object::LittleEndian>) -> Result<(Vec<Func>, Vec<Span>), ToolError> {
    let mut funcs: Vec<Func> = Vec::new();
    let mut by_addr: Vec<Span> = Vec::new();
    for c in bodies(f)? {
        by_addr.push((c.addr, c.size, funcs.len()));
        funcs.push(Func {
            addr: c.addr,
            name: c.name,
            body: c.body,
        });
    }
    Ok((funcs, by_addr))
}

/// Analyse `elf`: the deepest direct call chains of its entry points.
///
/// # Errors
/// [`ToolError`]: not an ELF, or without the cortex-m-rt stack symbols.
pub fn analyse(elf: &[u8]) -> Result<Report, ToolError> {
    let f = ElfFile32::<object::LittleEndian>::parse(elf).map_err(|_| ToolError::Elf)?;
    let sym = |n: &str| {
        f.symbols()
            .find(|s| s.name() == Ok(n))
            .map(|s| s.address())
            .ok_or(ToolError::Range("no _stack_start / _stack_end symbol"))
    };
    let stack = sym("_stack_start")?.saturating_sub(sym("_stack_end")?);
    let (funcs, by_addr) = functions(&f)?;
    let by_name: HashMap<&str, usize> = funcs
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.as_str(), i))
        .collect();
    let find = |a: u64| {
        let i = by_addr.partition_point(|x| x.0 <= a);
        (i > 0 && a < by_addr[i - 1].0 + by_addr[i - 1].1).then(|| by_addr[i - 1].2)
    };
    let resolve = |i: usize| {
        thunk_target(&funcs[i].name)
            .and_then(|t| by_name.get(t).copied())
            .unwrap_or(i)
    };
    let mut edges = Vec::with_capacity(funcs.len());
    let mut called = vec![false; funcs.len()];
    for (i, fun) in funcs.iter().enumerate() {
        let mut e: Vec<usize> = fun
            .body
            .calls
            .iter()
            .filter_map(|&t| find(t))
            .map(resolve)
            .filter(|&c| c != i)
            .collect();
        e.sort_unstable();
        e.dedup();
        for &c in &e {
            called[c] = true;
        }
        edges.push(e);
    }
    let n = funcs.len();
    let mut g = Graph {
        funcs,
        edges,
        state: vec![State::New; n],
        recursive: Vec::new(),
    };
    let mut roots: Vec<(u64, usize)> = Vec::new();
    for (i, &is_called) in called.iter().enumerate() {
        let d = g.depth(i);
        if !is_called && thunk_target(&g.funcs[i].name).is_none() {
            roots.push((d, i));
        }
    }
    roots.sort_unstable_by(|a, b| {
        b.0.cmp(&a.0)
            .then(g.funcs[a.1].addr.cmp(&g.funcs[b.1].addr))
    });
    let chains = roots.iter().map(|&(_, i)| g.chain(i)).collect();
    let mut recursive: Vec<String> = g
        .recursive
        .iter()
        .map(|&i| demangle(&g.funcs[i].name))
        .collect();
    recursive.sort();
    recursive.dedup();
    Ok(Report {
        chains,
        stack,
        recursive,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test data")]
mod tests {
    use super::*;

    fn code(hws: &[u16]) -> Vec<u8> {
        hws.iter().flat_map(|h| h.to_le_bytes()).collect()
    }

    #[test]
    fn frames_sum_every_stack_decrement() {
        let c = code(&[
            0xB5F0, // push {r4-r7, lr}             20
            0xE92D, 0x0F00, // push.w {r8-r11}      16
            0xED2D, 0x8B04, // vpush {d8-d9}        16
            0xF2AD, 0x4D34, // subw sp, sp, #0x434  1076
            0xF5AD, 0x5D80, // sub.w sp, sp, #4096  4096
            0xB082, // sub sp, #8                   8
            0xF84D, 0xED08, // str lr, [sp, #-8]!   8
            0xBD00, // pop {pc}
        ]);
        let b = scan(&c, 0x1000, |_| false);
        assert_eq!(b.frame, 20 + 16 + 16 + 0x434 + 4096 + 8 + 8);
        assert!(b.calls.is_empty());
    }

    #[test]
    fn calls_and_branches_out_of_the_function_are_edges() {
        let c = code(&[
            0xF000, 0xF801, // bl +2 → 0x1006 (inside: still a call)
            0xF7FF, 0xBFFA, // b.w −12 → 0x0FFC (outside: tail call)
            0xE7F8, // b −16 → 0x0FFC
            0xD0FF, // beq +... inside
            0x4770, // bx lr
        ]);
        let b = scan(&c, 0x1000, |_| false);
        assert_eq!(b.calls, vec![0x1006, 0x0FFC, 0x0FFC]);
    }

    #[test]
    fn literal_pools_are_skipped() {
        // A literal pool that looks like `push {r0-r7, lr}` and `bl`.
        let c = code(&[0xB580, 0x4770, 0xB5FF, 0xF000, 0xF800]);
        let b = scan(&c, 0x2000, |a| a >= 0x2004);
        assert_eq!(b.frame, 8);
        assert!(b.calls.is_empty());
    }

    #[test]
    fn modified_immediates() {
        assert_eq!(thumb_expand_imm(0x0FF), 0xFF);
        assert_eq!(thumb_expand_imm(0x1FF), 0x00FF_00FF);
        assert_eq!(thumb_expand_imm(0xD80), 0x1000);
        assert_eq!(required(10_000), 12_000 + 4096);
    }

    #[test]
    fn thunks_name_their_target() {
        assert_eq!(thunk_target("__Thumbv7ABSLongThunk__RNvf"), Some("_RNvf"));
        assert_eq!(thunk_target("_RNvf"), None);
    }
}
