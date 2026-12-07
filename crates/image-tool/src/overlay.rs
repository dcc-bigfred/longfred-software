//! Driver overlay of an application ELF (plan v1b §5.3, D36, D37).
//!
//! The firmware links the start-up and calibration code of the RTL8852BU
//! driver to run from SRAMX and SRAM4 with load addresses outside the chip
//! (`OVLSTORE`), so that it is in no flash image. It comes in two phases
//! that take turns in that RAM ([`PHASES`]): "start" (probe and start of the
//! chip, linked at the secure aliases `0x1400_0000` / `0x3004_0000`) and "run"
//! (channel, calibrations, TSSI, role; `0x0400_0000` / `0x2004_0000`). Here:
//!
//! - [`overlay`]: the overlay bytes ([`SECTIONS`] in this order: both
//!   phases, each SRAMX then SRAM4 — the order of the `.ovl` file);
//! - [`seal`]: their SHA-256 written into the application symbol
//!   `LF_OVERLAY_DIGEST` (names the file in U2) and that of each phase into
//!   `LF_OVERLAY_PHASES` (the firmware checks each copy in RAM against it);
//! - [`foreign_refs`]: resident code that refers to the overlay without
//!   being part of the AX dongle session (which loads it first), and data
//!   (vtables, function pointers) that refers to it — must be empty;
//! - [`phase_refs`]: references between the phases — directly, through a
//!   branch or thunk, or through resident code that a phase calls — must
//!   be empty (both need an ELF linked with `--emit-relocs`);
//! - [`probe_elf`]: the ELF without the overlay segments, for probe-rs
//!   (which cannot write them).

use std::collections::{HashMap, HashSet};

use object::elf;
use object::read::elf::{ElfFile32, FileHeader, ProgramHeader};
use object::{Object, ObjectSection, ObjectSymbol, RelocationTarget, SymbolKind};
use sha2::{Digest, Sha256};

use crate::ToolError;

/// Phases of the overlay with their sections (SRAMX, SRAM4), in the order
/// of the `.ovl` file.
pub const PHASES: [(&str, [&str; 2]); 2] = [
    ("start", [".ovl_start_x", ".ovl_start_4"]),
    ("run", [".ovl_run_x", ".ovl_run_4"]),
];
/// Overlay sections, in load order.
pub const SECTIONS: [&str; 4] = [
    PHASES[0].1[0],
    PHASES[0].1[1],
    PHASES[1].1[0],
    PHASES[1].1[1],
];
/// Symbol of the sealed digest of the whole overlay.
pub const DIGEST_SYMBOL: &str = "LF_OVERLAY_DIGEST";
/// Symbol of the sealed digests of the phases (`[[u8; 32]; 2]`).
pub const PHASES_SYMBOL: &str = "LF_OVERLAY_PHASES";
/// Linker symbols bounding the overlay regions (`board::overlay` reads them).
const BOUNDS: [&str; 8] = [
    "__sovl_start_x",
    "__eovl_start_x",
    "__sovl_start_4",
    "__eovl_start_4",
    "__sovl_run_x",
    "__eovl_run_x",
    "__sovl_run_4",
    "__eovl_run_4",
];

/// Resident code allowed to refer to the overlay: the dongle session of the
/// board, which calls `board::overlay::ensure_phase` before the driver
/// (own path of the function — for `<T as Trait>::f` the path of `T` — not a
/// fragment anywhere in the name).
///
/// Any other resident function that refers to the overlay (driver code such
/// as `runtime::control`, generic wrappers, drop glue, outlined code) is
/// allowed only when all its direct callers are, recursively; a function
/// without direct callers (task, vtable, function pointer) is not. Before
/// 2026-12-02 every name containing `longfred_rtl8852b::` passed, which
/// also admitted `runtime::RadioHandle` and the SME code generic over it —
/// they run in the Wi-Fi task from boot, before the overlay is loaded
/// (`mem-optimizations.md` N6).
const ALLOWED_CALLERS: [&str; 2] = [
    "longfred_firmware_lpc55::board::ax_dongle::",
    "longfred_firmware_lpc55::board::dongle::",
];

/// The firmware's dongle task (`bin/main.rs`), which only runs
/// `board::dongle::run` — inlined into it, and into the executor's
/// `TaskStorage<…>::poll` of that task.
const DONGLE_TASK: &str = "longfred_v1b::__dongle_task_task";

/// The driver crate whose code `memory.x` puts into the overlay; anything
/// else there is reported by [`stray_members`].
const OVERLAY_CRATE: &str = "longfred_rtl8852b::";

/// Own path of a demangled function name: `T::f` / `<T as Trait>::f` → `T…`.
fn own_path(d: &str) -> &str {
    d.strip_prefix('<').unwrap_or(d)
}

fn allowed(d: &str) -> bool {
    let p = own_path(d);
    if ALLOWED_CALLERS.iter().any(|a| p.starts_with(a)) || p.starts_with(DONGLE_TASK) {
        return true;
    }
    // `embassy_executor::raw::TaskStorage<longfred_v1b::__dongle_task_task…>`
    p.strip_prefix("embassy_executor::raw::")
        .and_then(|r| r.split_once('<'))
        .is_some_and(|(_, args)| args.starts_with(DONGLE_TASK))
}

/// Log wrappers of errors (`brief::Brief`, release images): `Debug` of
/// `Brief<T>` runs only on a value of `T`, like a method of `T`.
const LOG_WRAPPERS: [&str; 2] = [
    "longfred_app::brief::Brief<",
    "longfred_80211::brief::Brief<",
];

/// Function of the driver crate (or drop glue of its types, its future
/// polled through `longfred_80211::outline`, or `Debug` of a log wrapper of
/// its types).
fn overlay_member(d: &str) -> bool {
    let p = own_path(d);
    let p = own_path(p.strip_prefix("core::ptr::drop_glue::<").unwrap_or(p));
    let p = p
        .strip_prefix("longfred_80211::outline::Outlined<")
        .unwrap_or(p);
    let p = LOG_WRAPPERS
        .iter()
        .find_map(|w| p.strip_prefix(w))
        .unwrap_or(p);
    p.starts_with(OVERLAY_CRATE)
}

fn parse(elf: &[u8]) -> Result<ElfFile32<'_>, ToolError> {
    ElfFile32::parse(elf).map_err(|_| ToolError::Elf)
}

/// An overlay section.
struct Section<'a> {
    /// Index into [`PHASES`].
    phase: usize,
    range: core::ops::Range<u64>,
    data: &'a [u8],
}

/// The overlay sections present, in load order.
fn sections<'a>(f: &ElfFile32<'a>) -> Result<Vec<Section<'a>>, ToolError> {
    let mut out = Vec::new();
    for (phase, (_, names)) in PHASES.iter().enumerate() {
        for name in names {
            if let Some(s) = f.section_by_name(name) {
                let data = s.data().map_err(|_| ToolError::Elf)?;
                out.push(Section {
                    phase,
                    range: s.address()..s.address() + s.size(),
                    data,
                });
            }
        }
    }
    Ok(out)
}

/// SHA-256 of the whole overlay and of each phase.
fn digests(secs: &[Section<'_>]) -> ([u8; 32], [[u8; 32]; 2]) {
    let mut all = Sha256::new();
    let mut phases = [Sha256::new(), Sha256::new()];
    for s in secs {
        all.update(s.data);
        phases[s.phase].update(s.data);
    }
    let [a, b] = phases;
    (
        all.finalize().into(),
        [a.finalize().into(), b.finalize().into()],
    )
}

/// The overlay of an image and its SHA-256.
#[derive(Debug, PartialEq, Eq)]
pub struct Overlay {
    /// The `.ovl` file contents.
    pub data: Vec<u8>,
    /// Their SHA-256 (sealed into the application).
    pub sha256: [u8; 32],
}

/// The overlay bytes of `elf` (empty: no overlay).
///
/// # Errors
/// [`ToolError::Elf`].
pub fn overlay(elf: &[u8]) -> Result<Vec<u8>, ToolError> {
    let f = parse(elf)?;
    Ok(sections(&f)?
        .into_iter()
        .flat_map(|s| s.data.to_vec())
        .collect())
}

/// Size of each phase of `elf` in bytes (both 0: no overlay).
///
/// # Errors
/// [`ToolError::Elf`].
pub fn phase_sizes(elf: &[u8]) -> Result<[usize; 2], ToolError> {
    let f = parse(elf)?;
    let mut out = [0; 2];
    for s in sections(&f)? {
        out[s.phase] += s.data.len();
    }
    Ok(out)
}

/// File offset of the `len`-byte symbol `name` in `elf`.
fn symbol_offset(f: &ElfFile32<'_>, name: &str, len: u64) -> Result<usize, ToolError> {
    let sym = f
        .symbols()
        .find(|s| s.name() == Ok(name))
        .ok_or(ToolError::Range(
            "no LF_OVERLAY_DIGEST / LF_OVERLAY_PHASES symbol",
        ))?;
    let idx = sym
        .section_index()
        .ok_or(ToolError::Range("overlay digest symbol not in a section"))?;
    let sec = f.section_by_index(idx).map_err(|_| ToolError::Elf)?;
    let (off, size) = sec.file_range().ok_or(ToolError::Range(
        "overlay digest symbol in a section without data",
    ))?;
    let rel = sym.address() - sec.address();
    if sym.size() != len || rel + len > size {
        return Err(ToolError::Range("overlay digest symbol of the wrong size"));
    }
    usize::try_from(off + rel).map_err(|_| ToolError::Elf)
}

/// Bytes of the `N`-byte symbol `name` in `elf`.
fn symbol_bytes<const N: usize>(elf: &[u8], name: &str) -> Result<[u8; N], ToolError> {
    let at = symbol_offset(&parse(elf)?, name, N as u64)?;
    let mut d = [0u8; N];
    d.copy_from_slice(elf.get(at..at + N).ok_or(ToolError::Elf)?);
    Ok(d)
}

/// The digest sealed into `elf` (`None`: no overlay; all zero: unsealed).
///
/// # Errors
/// [`ToolError`].
pub fn sealed_digest(elf: &[u8]) -> Result<Option<[u8; 32]>, ToolError> {
    let f = parse(elf)?;
    if sections(&f)?.iter().all(|s| s.data.is_empty()) {
        return Ok(None);
    }
    symbol_bytes(elf, DIGEST_SYMBOL).map(Some)
}

/// The overlay of `elf` and its digest, checked against the sealed ones
/// (whole file and each phase; `None`: no overlay).
///
/// # Errors
/// [`ToolError::Unsealed`] when the image was not sealed or changed after.
pub fn checked(elf: &[u8]) -> Result<Option<Overlay>, ToolError> {
    let Some(sealed) = sealed_digest(elf)? else {
        return Ok(None);
    };
    let f = parse(elf)?;
    let secs = sections(&f)?;
    let (sha256, phases) = digests(&secs);
    let sealed_phases: [u8; 64] = symbol_bytes(elf, PHASES_SYMBOL)?;
    if sha256 == sealed && phases.concat() == sealed_phases {
        let data = secs.iter().flat_map(|s| s.data.to_vec()).collect();
        Ok(Some(Overlay { data, sha256 }))
    } else {
        Err(ToolError::Unsealed)
    }
}

/// Write the SHA-256 of the overlay into `LF_OVERLAY_DIGEST` and those of
/// its phases into `LF_OVERLAY_PHASES` (in place). Returns the digest of the
/// whole overlay, `None` (unchanged) without an overlay.
///
/// # Errors
/// [`ToolError`].
pub fn seal(elf: &mut [u8]) -> Result<Option<[u8; 32]>, ToolError> {
    let (at, at_phases, d, phases) = {
        let f = parse(elf)?;
        let secs = sections(&f)?;
        if secs.iter().all(|s| s.data.is_empty()) {
            return Ok(None);
        }
        let (d, phases) = digests(&secs);
        (
            symbol_offset(&f, DIGEST_SYMBOL, 32)?,
            symbol_offset(&f, PHASES_SYMBOL, 64)?,
            d,
            phases,
        )
    };
    elf.get_mut(at..at + 32)
        .ok_or(ToolError::Elf)?
        .copy_from_slice(&d);
    elf.get_mut(at_phases..at_phases + 64)
        .ok_or(ToolError::Elf)?
        .copy_from_slice(&phases.concat());
    Ok(Some(d))
}

/// Copy of `elf` whose loadable segments outside the chip (the overlay load
/// addresses) are `PT_NULL`, so that probe-rs flashes the rest.
///
/// # Errors
/// [`ToolError::Elf`].
pub fn probe_elf(elf: &[u8]) -> Result<Vec<u8>, ToolError> {
    let header =
        elf::FileHeader32::<object::LittleEndian>::parse(elf).map_err(|_| ToolError::Elf)?;
    let e = header.endian().map_err(|_| ToolError::Elf)?;
    let phoff = usize::try_from(header.e_phoff.get(e)).map_err(|_| ToolError::Elf)?;
    let phentsize = usize::from(header.e_phentsize.get(e));
    let phdrs = header.program_headers(e, elf).map_err(|_| ToolError::Elf)?;
    let mut out = elf.to_vec();
    for (i, ph) in phdrs.iter().enumerate() {
        if ph.p_type(e) == elf::PT_LOAD && ph.p_filesz(e) > 0 && ph.p_paddr(e) >= 0x7000_0000 {
            let at = phoff + i * phentsize;
            out.get_mut(at..at + 4)
                .ok_or(ToolError::Elf)?
                .copy_from_slice(&elf::PT_NULL.to_le_bytes());
        }
    }
    Ok(out)
}

/// One resident reference into the overlay that is not allowed.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ForeignRef {
    /// Referring function (demangled) or `section+offset` for data.
    pub from: String,
    /// Overlay symbol referred to (demangled).
    pub to: String,
}

fn demangle(s: &str) -> String {
    format!("{:#}", rustc_demangle::demangle(s))
}

/// One relocation outside the debug sections.
struct Ref {
    /// Function containing the referring location (`None`: data).
    from: Option<String>,
    /// Symbol referred to.
    to: String,
    /// Section of the referring location.
    section: String,
    /// Referring location.
    at: u64,
}

/// The references of an image, for [`foreign_refs`] and [`phase_refs`].
struct RefGraph {
    /// Overlay sections: address range and phase.
    ranges: Vec<(core::ops::Range<u64>, usize)>,
    refs: Vec<Ref>,
    /// Symbols defined in an overlay section, with their phase (absolute
    /// linker symbols such as `_stack_start`, = start of SRAM4, are not).
    ovl_syms: HashMap<String, usize>,
    /// Indices into `refs` by the symbol referred to.
    by_target: HashMap<String, Vec<usize>>,
}

impl RefGraph {
    fn new(f: &ElfFile32<'_>) -> Result<Self, ToolError> {
        let ranges = sections(f)?
            .into_iter()
            .map(|s| (s.range, s.phase))
            .collect();
        // Functions by address, for the owner of a relocation.
        let mut funcs: Vec<(u64, u64, &str)> = f
            .symbols()
            .filter(|s| s.kind() == SymbolKind::Text && s.size() > 0)
            .filter_map(|s| Some((s.address() & !1, s.size(), s.name().ok()?)))
            .collect();
        funcs.sort_unstable();
        let owner = |a: u64| {
            let i = funcs.partition_point(|x| x.0 <= a);
            funcs[..i]
                .iter()
                .rev()
                .take(8)
                .find(|x| a < x.0 + x.1)
                .map(|x| x.2.to_owned())
        };
        let mut refs = Vec::new();
        for sec in f.sections() {
            let name = sec.name().unwrap_or("");
            if name.starts_with(".debug") || sec.address() == 0 {
                continue;
            }
            for (at, r) in sec.relocations() {
                // (In an executable the offset is the address.)
                let RelocationTarget::Symbol(si) = r.target() else {
                    continue;
                };
                let Ok(sym) = f.symbol_by_index(si) else {
                    continue;
                };
                refs.push(Ref {
                    from: owner(at),
                    to: sym.name().unwrap_or("").to_owned(),
                    section: name.to_owned(),
                    at,
                });
            }
        }
        if refs.is_empty() {
            return Err(ToolError::Range("no relocations: link with --emit-relocs"));
        }
        let mut by_target: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, r) in refs.iter().enumerate() {
            by_target.entry(r.to.clone()).or_default().push(i);
        }
        let mut ovl_idx = HashMap::new();
        for s in f.sections() {
            let n = s.name().unwrap_or("");
            if let Some(p) = PHASES.iter().position(|(_, secs)| secs.contains(&n)) {
                ovl_idx.insert(s.index(), p);
            }
        }
        let ovl_syms = f
            .symbols()
            .filter(|s| s.kind() != SymbolKind::Section)
            .filter_map(|s| {
                let p = *ovl_idx.get(&s.section_index()?)?;
                let n = s.name().ok()?;
                (!BOUNDS.contains(&n)).then(|| (n.to_owned(), p))
            })
            .collect();
        Ok(Self {
            ranges,
            refs,
            ovl_syms,
            by_target,
        })
    }

    /// Phase of the overlay code at `a` (`None`: resident).
    fn phase_at(&self, a: u64) -> Option<usize> {
        self.ranges
            .iter()
            .find(|r| r.0.contains(&(a & !1)))
            .map(|r| r.1)
    }

    fn in_overlay(&self, a: u64) -> bool {
        self.phase_at(a).is_some()
    }

    /// Collect into `bad` the entry points through which the reference `r`
    /// can run without the dongle session: a data reference (vtable,
    /// function pointer, vector table) or a function without direct callers
    /// on a chain of direct callers that leaves the allowed code.
    fn check(&self, r: &Ref, seen: &mut Vec<String>, bad: &mut Vec<String>) {
        if self.in_overlay(r.at) {
            return;
        }
        let Some(name) = &r.from else {
            bad.push(format!("{}+{:#x}", r.section, r.at));
            return;
        };
        let d = demangle(name);
        if allowed(&d) || seen.contains(name) {
            return;
        }
        seen.push(name.clone());
        let callers = self.by_target.get(name).map_or(&[][..], Vec::as_slice);
        if callers.is_empty() {
            bad.push(d);
            return;
        }
        for &i in callers {
            self.check(&self.refs[i], seen, bad);
        }
    }
}

/// Resident references into the overlay that are not from the allowed code
/// (see the module doc). `elf` must be linked with `--emit-relocs`.
///
/// Outlined code (`OUTLINED_FUNCTION_*`, LLVM's machine outliner) counts as
/// its callers. Data that refers to the overlay (a vtable entry, a function
/// pointer) is always reported: with two phases a value may outlive the
/// phase whose code its vtable names (`Debug` of the driver's errors stays
/// resident for that, `memory.x` `.text_keep`).
///
/// # Errors
/// [`ToolError`]: no relocations (not linked with `--emit-relocs`).
pub fn foreign_refs(elf: &[u8]) -> Result<Vec<ForeignRef>, ToolError> {
    let f = parse(elf)?;
    let g = RefGraph::new(&f)?;
    let mut out = Vec::new();
    for r in &g.refs {
        if !g.ovl_syms.contains_key(&r.to) || g.in_overlay(r.at) {
            continue;
        }
        let to = demangle(&r.to);
        let mut bad = Vec::new();
        g.check(r, &mut Vec::new(), &mut bad);
        let first = r.from.as_deref().map_or_else(String::new, demangle);
        out.extend(bad.into_iter().map(|root| ForeignRef {
            from: if root == first {
                root
            } else {
                format!("{first} (reachable from {root})")
            },
            to: to.clone(),
        }));
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// One reference from a phase of the overlay to the other one.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PhaseRef {
    /// Phase the reference starts in ([`PHASES`] name).
    pub phase: &'static str,
    /// Referring function (demangled); `… via <resident>` when the phase
    /// reaches it through resident code.
    pub from: String,
    /// Symbol or address of the other phase (demangled).
    pub to: String,
}

/// A code reference for [`cross_phase`]: from function `from` (`None`:
/// data) in phase `from_phase` (`None`: resident) to symbol `to` in
/// `to_phase`.
struct Edge<'a> {
    from: Option<&'a str>,
    from_phase: Option<usize>,
    to: &'a str,
    to_phase: Option<usize>,
}

/// References between the phases in `edges`: a phase that refers to the
/// other one directly, or calls resident code that does (any depth). Both
/// would run code of the phase that is not in RAM.
fn cross_phase(edges: &[Edge<'_>]) -> Vec<PhaseRef> {
    let mut by_from: HashMap<&str, Vec<&Edge<'_>>> = HashMap::new();
    for e in edges {
        if let Some(f) = e.from {
            by_from.entry(f).or_default().push(e);
        }
    }
    let mut out = Vec::new();
    for (p, (phase, _)) in PHASES.iter().enumerate() {
        // Direct references, and the resident functions the phase calls.
        let mut todo: Vec<(&str, &str)> = Vec::new();
        for e in edges.iter().filter(|e| e.from_phase == Some(p)) {
            match e.to_phase {
                Some(q) if q != p => out.push(PhaseRef {
                    phase,
                    from: demangle(e.from.unwrap_or("?")),
                    to: demangle(e.to),
                }),
                Some(_) => {}
                None => todo.push((e.to, e.from.unwrap_or("?"))),
            }
        }
        let mut seen: HashSet<&str> = HashSet::new();
        while let Some((f, entry)) = todo.pop() {
            if !seen.insert(f) {
                continue;
            }
            for e in by_from.get(f).map_or(&[][..], Vec::as_slice) {
                match e.to_phase {
                    Some(q) if q != p => out.push(PhaseRef {
                        phase,
                        from: format!("{} via {}", demangle(entry), demangle(f)),
                        to: demangle(e.to),
                    }),
                    Some(_) => {}
                    None => todo.push((e.to, entry)),
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Target of an lld thunk `movw ip, #lo; movt ip, #hi; bx ip` (Thumb-2).
fn thunk_target(code: &[u8]) -> Option<u64> {
    let hw = |i: usize| -> Option<u32> {
        Some(u32::from(u16::from_le_bytes(
            code.get(2 * i..2 * i + 2)?.try_into().ok()?,
        )))
    };
    // T3 encoding: imm16 = imm4:i:imm3:imm8
    let imm16 =
        |a: u32, b: u32| (a & 0xF) << 12 | (a >> 10 & 1) << 11 | (b >> 12 & 7) << 8 | b & 0xFF;
    let (a0, b0, a1, b1) = (hw(0)?, hw(1)?, hw(2)?, hw(3)?);
    (a0 & 0xFBF0 == 0xF240 && a1 & 0xFBF0 == 0xF2C0)
        .then(|| u64::from(imm16(a1, b1) << 16 | imm16(a0, b0)))
}

/// References between the phases of the overlay (must be empty): from the
/// relocations of `elf` (linked with `--emit-relocs`) — a phase referring
/// to a symbol of the other one, or calling resident code that does — and
/// from its code: branch targets and thunk targets of each phase that lie
/// in the other one (a thunk of one phase reused by the other; the phases
/// are linked at different aliases so that this cannot happen).
///
/// # Errors
/// [`ToolError`]: no relocations (not linked with `--emit-relocs`).
pub fn phase_refs(elf: &[u8]) -> Result<Vec<PhaseRef>, ToolError> {
    let f = parse(elf)?;
    let g = RefGraph::new(&f)?;
    let code_section = |s: &str| s.starts_with(".text") || SECTIONS.contains(&s);
    let edges: Vec<Edge<'_>> = g
        .refs
        .iter()
        .filter(|r| code_section(&r.section) && !BOUNDS.contains(&r.to.as_str()))
        .map(|r| Edge {
            from: r.from.as_deref(),
            from_phase: g.phase_at(r.at),
            to: &r.to,
            to_phase: g.ovl_syms.get(&r.to).copied(),
        })
        .collect();
    let mut out = cross_phase(&edges);
    // Branches and thunks as linked.
    let le = ElfFile32::<object::LittleEndian>::parse(elf).map_err(|_| ToolError::Elf)?;
    for c in crate::stack::bodies(&le)? {
        let Some(p) = g.phase_at(c.addr) else {
            continue;
        };
        let targets = if c.name.starts_with("__") && c.name.contains("Thunk_") {
            thunk_target(c.bytes).into_iter().collect()
        } else {
            c.body.calls
        };
        for t in targets {
            if let Some(q) = g.phase_at(t).filter(|&q| q != p) {
                out.push(PhaseRef {
                    phase: PHASES[p].0,
                    from: demangle(&c.name),
                    to: format!("{t:#x} (phase {})", PHASES[q].0),
                });
            }
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// Functions in the overlay sections outside the driver crate
/// ([`OVERLAY_CRATE`]): monomorphisations that matched the `memory.x`
/// patterns only through a type parameter (N7). Not an error — size and
/// surprises; printed by `overlay-refs` as a note.
///
/// # Errors
/// [`ToolError::Elf`].
pub fn stray_members(elf: &[u8]) -> Result<Vec<String>, ToolError> {
    let f = parse(elf)?;
    let ranges: Vec<_> = sections(&f)?.into_iter().map(|s| s.range).collect();
    let mut out: Vec<String> = f
        .symbols()
        .filter(|s| s.kind() == SymbolKind::Text && s.size() > 0)
        .filter(|s| ranges.iter().any(|r| r.contains(&(s.address() & !1))))
        .filter_map(|s| s.name().ok())
        .filter(|n| !n.starts_with("__") && !n.contains("Thunk_"))
        .map(demangle)
        .filter(|d| !overlay_member(d))
        .collect();
    out.sort();
    out.dedup();
    Ok(out)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    reason = "test data"
)]
mod tests {
    use super::*;
    use crate::{app_bin, flash_image, merged_bin};
    use longfred_proto::image::{LPC55_FOOTER_LEN, Lpc55Footer, OVERLAY_PREFIX_LEN, OverlayPrefix};

    /// Offsets of the digest symbols in the application of
    /// `elf_with_overlay`.
    const DIGEST_AT: usize = 16;
    const PHASES_AT: usize = 48;

    /// ELF32 like the linker's: the application at 0x4000 (with the digest
    /// symbols) and overlay sections `(name, address, bytes)` loaded from
    /// `0x7000_0000` on.
    #[allow(clippy::too_many_lines, reason = "one ELF, field by field")]
    fn elf_with_overlay(app: &[u8], ovls: &[(&str, u32, &[u8])]) -> Vec<u8> {
        let w32 = |e: &mut Vec<u8>, v: u32| e.extend_from_slice(&v.to_le_bytes());
        let app_off = 256usize;
        let ovl_len: usize = ovls.iter().map(|o| o.2.len()).sum();
        let strtab = b"\0LF_OVERLAY_DIGEST\0LF_OVERLAY_PHASES\0";
        let mut shstrtab = b"\0.text\0".to_vec();
        let mut ovl_names = Vec::new();
        for (name, _, _) in ovls {
            ovl_names.push(shstrtab.len() as u32);
            shstrtab.extend_from_slice(name.as_bytes());
            shstrtab.push(0);
        }
        let symtab_name = shstrtab.len() as u32;
        shstrtab.extend_from_slice(b".symtab\0.strtab\0.shstrtab\0");
        let str_off = app_off + app.len() + ovl_len;
        let shstr_off = str_off + strtab.len();
        let sym_off = (shstr_off + shstrtab.len() + 3) & !3;
        let sh_off = sym_off + 48;
        let phnum = 1 + ovls.len();
        let shnum = 5 + ovls.len();
        let mut e = vec![0x7F, b'E', b'L', b'F', 1, 1, 1];
        e.resize(16, 0);
        e.extend_from_slice(&2u16.to_le_bytes());
        e.extend_from_slice(&40u16.to_le_bytes());
        w32(&mut e, 1);
        w32(&mut e, 0x4000);
        w32(&mut e, 52);
        w32(&mut e, sh_off as u32);
        w32(&mut e, 0);
        for v in [52u16, 32, phnum as u16, 40, shnum as u16, shnum as u16 - 1] {
            e.extend_from_slice(&v.to_le_bytes());
        }
        let ph = |e: &mut Vec<u8>, off: usize, vaddr: u32, paddr: u32, len: usize| {
            for v in [1, off as u32, vaddr, paddr, len as u32, len as u32, 5, 4] {
                e.extend_from_slice(&v.to_le_bytes());
            }
        };
        ph(&mut e, app_off, 0x4000, 0x4000, app.len());
        let mut off = app_off + app.len();
        let mut lma = 0x7000_0000u32;
        for (_, vaddr, data) in ovls {
            ph(&mut e, off, *vaddr, lma, data.len());
            off += data.len();
            lma += data.len() as u32;
        }
        e.resize(app_off, 0);
        e.extend_from_slice(app);
        for (_, _, data) in ovls {
            e.extend_from_slice(data);
        }
        e.extend_from_slice(strtab);
        e.extend_from_slice(&shstrtab);
        e.resize(sym_off, 0);
        e.extend_from_slice(&[0; 16]);
        for (name, at, len) in [(1u32, DIGEST_AT, 32u32), (19, PHASES_AT, 64)] {
            w32(&mut e, name);
            w32(&mut e, 0x4000 + at as u32);
            w32(&mut e, len);
            e.extend_from_slice(&[0x11, 0]);
            e.extend_from_slice(&1u16.to_le_bytes());
        }
        let sh = |e: &mut Vec<u8>, v: [u32; 10]| {
            v.iter().for_each(|x| e.extend_from_slice(&x.to_le_bytes()))
        };
        sh(&mut e, [0; 10]);
        sh(
            &mut e,
            [
                1,
                1,
                6,
                0x4000,
                app_off as u32,
                app.len() as u32,
                0,
                0,
                4,
                0,
            ],
        );
        let mut off = app_off + app.len();
        for ((_, vaddr, data), name) in ovls.iter().zip(&ovl_names) {
            sh(
                &mut e,
                [
                    *name,
                    1,
                    6,
                    *vaddr,
                    off as u32,
                    data.len() as u32,
                    0,
                    0,
                    4,
                    0,
                ],
            );
            off += data.len();
        }
        let strtab_idx = 3 + ovls.len() as u32;
        sh(
            &mut e,
            [
                symtab_name,
                2,
                0,
                0,
                sym_off as u32,
                48,
                strtab_idx,
                1,
                4,
                16,
            ],
        );
        sh(
            &mut e,
            [
                symtab_name + 8,
                3,
                0,
                0,
                str_off as u32,
                strtab.len() as u32,
                0,
                0,
                1,
                0,
            ],
        );
        sh(
            &mut e,
            [
                symtab_name + 16,
                3,
                0,
                0,
                shstr_off as u32,
                shstrtab.len() as u32,
                0,
                0,
                1,
                0,
            ],
        );
        e
    }

    /// Application, phase "start" (SRAMX) and phase "run" (SRAMX, SRAM4).
    fn fixture() -> (Vec<u8>, Vec<u8>, [Vec<u8>; 3]) {
        let mut app: Vec<u8> = (0..600u32).map(|i| (i * 7) as u8).collect();
        app[DIGEST_AT..PHASES_AT + 64].fill(0);
        let a: Vec<u8> = (0..300u32).map(|i| (i * 13) as u8).collect();
        let b: Vec<u8> = (0..200u32).map(|i| (i * 17) as u8).collect();
        let c: Vec<u8> = (0..100u32).map(|i| (i * 19) as u8).collect();
        let elf = elf_with_overlay(
            &app,
            &[
                (".ovl_start_x", 0x1400_0000, &a),
                (".ovl_run_x", 0x0400_0000, &b),
                (".ovl_run_4", 0x2004_0000, &c),
            ],
        );
        (elf, app, [a, b, c])
    }

    #[test]
    fn seal_writes_the_overlay_digests_into_the_application() {
        let (mut elf, app, [a, b, c]) = fixture();
        let ovl = [&a[..], &b[..], &c[..]].concat();
        assert_eq!(overlay(&elf).unwrap(), ovl);
        assert_eq!(phase_sizes(&elf).unwrap(), [300, 300]);
        assert_eq!(sealed_digest(&elf).unwrap(), Some([0; 32]));
        assert_eq!(checked(&elf), Err(ToolError::Unsealed));
        let d = seal(&mut elf).unwrap().unwrap();
        assert_eq!(d, <[u8; 32]>::from(Sha256::digest(&ovl)));
        assert_eq!(
            checked(&elf).unwrap(),
            Some(Overlay {
                data: ovl,
                sha256: d
            })
        );
        let (start, flash) = flash_image(&elf).unwrap();
        assert_eq!(start, 0x4000, "the overlay is in no flash image");
        assert_eq!(&flash[DIGEST_AT..DIGEST_AT + 32], &d);
        // The phases: "start" = the first section, "run" = the other two.
        assert_eq!(&flash[PHASES_AT..PHASES_AT + 32], &Sha256::digest(&a)[..]);
        let run = [&b[..], &c[..]].concat();
        assert_eq!(
            &flash[PHASES_AT + 32..PHASES_AT + 64],
            &Sha256::digest(&run)[..]
        );
        assert_eq!(&flash[..DIGEST_AT], &app[..DIGEST_AT]);
        // A phase digest changed after sealing: refused.
        let mut changed = elf.clone();
        changed[256 + PHASES_AT + 40] ^= 1;
        assert_eq!(checked(&changed), Err(ToolError::Unsealed));
    }

    #[test]
    fn ota_file_carries_the_overlay_before_the_application() {
        let (mut elf, _, parts) = fixture();
        let ovl = parts.concat();
        assert_eq!(
            app_bin(&elf, "longfred-v1b-ax", "0.1.0"),
            Err(ToolError::Unsealed)
        );
        let boot = elf_with_overlay(&[1, 2, 3], &[]);
        assert_eq!(merged_bin(&boot, &elf), Err(ToolError::Unsealed));
        let d = seal(&mut elf).unwrap().unwrap();
        let f = app_bin(&elf, "longfred-v1b-ax", "0.1.0").unwrap();
        let p: [u8; OVERLAY_PREFIX_LEN] = f[..OVERLAY_PREFIX_LEN].try_into().unwrap();
        let p = OverlayPrefix::decode(&p).unwrap();
        assert_eq!((p.len as usize, p.sha256), (ovl.len(), d));
        let rest = &f[OVERLAY_PREFIX_LEN..];
        assert_eq!(&rest[..ovl.len()], &ovl[..]);
        let footer = Lpc55Footer::decode(&rest[rest.len() - LPC55_FOOTER_LEN..]).unwrap();
        assert_eq!(footer.overlay_sha256, d);
        assert_eq!(footer.image_len as usize, 600);
        // Changed after sealing: refused.
        let mut changed = elf.clone();
        let ovl_off = 256 + 600;
        changed[ovl_off] ^= 1;
        assert_eq!(app_bin(&changed, "x", "y"), Err(ToolError::Unsealed));
    }

    #[test]
    fn probe_elf_drops_the_overlay_segments() {
        let (elf, _, _) = fixture();
        let p = probe_elf(&elf).unwrap();
        let ty = |e: &[u8], i: usize| {
            u32::from_le_bytes(e[52 + 32 * i..56 + 32 * i].try_into().unwrap())
        };
        assert_eq!(
            [ty(&p, 0), ty(&p, 1), ty(&p, 2), ty(&p, 3)],
            [elf::PT_LOAD, elf::PT_NULL, elf::PT_NULL, elf::PT_NULL]
        );
        assert_eq!(flash_image(&p).unwrap(), flash_image(&elf).unwrap());
    }

    #[test]
    fn only_the_dongle_session_may_call_into_the_overlay() {
        assert!(allowed(
            "longfred_firmware_lpc55::board::ax_dongle::bring_up::<F>::{closure#0}"
        ));
        assert!(allowed(
            "<longfred_firmware_lpc55::board::ax_dongle::UsbRegs as longfred_rtl8852b::hci::RegIo>::read"
        ));
        // Driver runtime and SME generics: only through their callers.
        assert!(!allowed(
            "<longfred_rtl8852b::runtime::RadioHandle as longfred_80211::sme::Radio>::join"
        ));
        assert!(!allowed(
            "longfred_80211::sme::associate::<longfred_firmware_lpc55::board::dongle::X>"
        ));
        assert!(!allowed("longfred_rtl8852b::runtime::control::<A>"));
        assert!(allowed(
            "<embassy_executor::raw::TaskStorage<longfred_v1b::__dongle_task_task::{closure#0}>>::poll"
        ));
        assert!(!allowed(
            "<embassy_executor::raw::TaskStorage<longfred_v1b::__wifi_task_task::{closure#0}>>::poll"
        ));
        assert!(overlay_member(
            "core::ptr::drop_glue::<longfred_rtl8852b::chip::start<A>::{closure#0}>"
        ));
        assert!(overlay_member(
            "<longfred_rtl8852b::chip::StartError<E> as core::fmt::Debug>::fmt"
        ));
        assert!(overlay_member(
            "<longfred_app::brief::Brief<longfred_rtl8852b::chip::StartError<E>> as core::fmt::Debug>::fmt"
        ));
        assert!(!overlay_member(
            "<longfred_80211::brief::Brief<longfred_firmware_lpc55::board::usb1_host::UsbError> as core::fmt::Debug>::fmt"
        ));
        assert!(overlay_member(
            "core::ptr::drop_glue::<<longfred_rtl8852b::fwhdr::FileImage<F>>::open::{closure#0}>"
        ));
        assert!(overlay_member(
            "<longfred_80211::outline::Outlined<longfred_rtl8852b::probe::probe<A>::{closure#0}> as core::future::future::Future>::poll"
        ));
        assert!(!overlay_member("longfred_80211::sme::associate::<X>"));
    }

    #[test]
    fn a_phase_may_not_reach_the_other_one() {
        let (start, run) = (Some(0), Some(1));
        let e = |from: &'static str, from_phase, to: &'static str, to_phase| Edge {
            from: Some(from),
            from_phase,
            to,
            to_phase,
        };
        let edges = [
            // start → run directly
            e("s_direct", start, "r_a", run),
            // start → resident → resident → run
            e("s_via", start, "h1", None),
            e("h1", None, "h2", None),
            e("h2", None, "r_b", run),
            // run → resident → run, and within a phase: fine
            e("r_c", run, "h3", None),
            e("h3", None, "r_d", run),
            e("s_ok", start, "s_direct", start),
            // resident → both phases (the session switching them): the
            // business of `foreign_refs`
            e("session", None, "s_ok", start),
            e("session", None, "r_c", run),
            // run → resident that loops back to itself
            e("r_d", run, "h4", None),
            e("h4", None, "h4", None),
        ];
        let got = cross_phase(&edges);
        let got: Vec<_> = got
            .iter()
            .map(|r| (r.phase, r.from.as_str(), r.to.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("start", "s_direct", "r_a"),
                ("start", "s_via via h2", "r_b"),
            ]
        );
    }

    #[test]
    fn thunks_are_decoded() {
        // lld: movw ip, #0xebff; movt ip, #0x6; bx ip
        let code = [0x4E, 0xF6, 0xFF, 0x3C, 0xC0, 0xF2, 0x06, 0x0C, 0x60, 0x47];
        assert_eq!(thunk_target(&code), Some(0x6_EBFF));
        // movw ip, #0x5678; movt ip, #0x1234
        let code = [0x45, 0xF2, 0x78, 0x6C, 0xC1, 0xF2, 0x34, 0x2C, 0x60, 0x47];
        assert_eq!(thunk_target(&code), Some(0x1234_5678));
        assert_eq!(thunk_target(&[0x60, 0x47]), None);
    }

    #[test]
    fn images_without_an_overlay_are_unchanged() {
        let mut elf = elf_with_overlay(&[0u8; 128], &[(".ovl_run_x", 0x0400_0000, &[])]);
        assert_eq!(seal(&mut elf).unwrap(), None);
        assert_eq!(checked(&elf).unwrap(), None);
        assert_eq!(phase_sizes(&elf).unwrap(), [0, 0]);
        let f = app_bin(&elf, "longfred-v1b", "0.1.0").unwrap();
        assert_eq!(f.len(), 128 + LPC55_FOOTER_LEN);
        assert!(!Lpc55Footer::decode(&f[128..]).unwrap().has_overlay());
    }
}
