//! `LongFred` v1b image files (see the library):
//!
//! ```text
//! longfred-image app <app.elf> <name> <version> <out.app.bin>
//! longfred-image merge <boot.elf> <app.elf> <out.bin>
//! longfred-image seal <app.elf>             # overlay digests into the ELF
//! longfred-image overlay <app.elf> <out.ovl>
//! longfred-image overlay-refs <app.elf>     # fails on foreign / cross-phase references
//! longfred-image probe-elf <app.elf> <out.elf>
//! longfred-image stack-depth <app.elf>      # fails when the stack may not fit
//! ```

use std::process::ExitCode;

use longfred_image_tool::{ToolError, app_bin, merged_bin, overlay, stack};

const USAGE: &str = "usage: longfred-image app <app.elf> <name> <version> <out.app.bin>
       longfred-image merge <boot.elf> <app.elf> <out.bin>
       longfred-image seal <app.elf>
       longfred-image overlay <app.elf> <out.ovl>
       longfred-image overlay-refs <app.elf>
       longfred-image probe-elf <app.elf> <out.elf>
       longfred-image stack-depth <app.elf>";

fn hex(d: &[u8]) -> String {
    use std::fmt::Write;
    d.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn write(out: &str, data: &[u8]) -> Result<(), String> {
    std::fs::write(out, data).map_err(|e| format!("{out}: {e}"))?;
    println!("{out}: {} bytes", data.len());
    Ok(())
}

fn run(args: &[String]) -> Result<(), String> {
    let read = |p: &String| std::fs::read(p).map_err(|e| format!("{p}: {e}"));
    let err = |e: ToolError| format!("{e:?}");
    match args {
        [cmd, elf, name, version, out] if cmd == "app" => {
            write(out, &app_bin(&read(elf)?, name, version).map_err(err)?)
        }
        [cmd, boot, app, out] if cmd == "merge" => {
            write(out, &merged_bin(&read(boot)?, &read(app)?).map_err(err)?)
        }
        [cmd, elf] if cmd == "seal" => {
            let mut data = read(elf)?;
            match overlay::seal(&mut data).map_err(err)? {
                Some(d) => {
                    std::fs::write(elf, &data).map_err(|e| format!("{elf}: {e}"))?;
                    let [start, run] = overlay::phase_sizes(&data).map_err(err)?;
                    println!(
                        "{elf}: overlay {} bytes (phase start {start}, run {run}), sha256 {}",
                        start + run,
                        hex(&d)
                    );
                }
                None => println!("{elf}: no overlay"),
            }
            Ok(())
        }
        [cmd, elf, out] if cmd == "overlay" => match overlay::checked(&read(elf)?).map_err(err)? {
            Some(o) => write(out, &o.data),
            None => Err(format!("{elf}: no overlay")),
        },
        [cmd, elf] if cmd == "overlay-refs" => {
            let data = read(elf)?;
            for m in overlay::stray_members(&data).map_err(err)? {
                eprintln!("note: in the overlay outside the driver crate: {m}");
            }
            let refs = overlay::foreign_refs(&data).map_err(err)?;
            for r in &refs {
                eprintln!("error: {} -> {}", r.from, r.to);
            }
            let cross = overlay::phase_refs(&data).map_err(err)?;
            for r in &cross {
                eprintln!("error: phase {}: {} -> {}", r.phase, r.from, r.to);
            }
            match (refs.len(), cross.len()) {
                (0, 0) => {
                    println!("{elf}: overlay references ok");
                    Ok(())
                }
                (n, 0) => Err(format!(
                    "{elf}: {n} references into the overlay from code that does not load it"
                )),
                (n, m) => Err(format!(
                    "{elf}: {n} references into the overlay from code that does not load it, \
                     {m} between its phases (keep shared functions resident: memory.x .text_keep)"
                )),
            }
        }
        [cmd, elf, out] if cmd == "probe-elf" => {
            write(out, &overlay::probe_elf(&read(elf)?).map_err(err)?)
        }
        [cmd, elf] if cmd == "stack-depth" => stack_depth(elf, &read(elf)?),
        _ => Err(USAGE.into()),
    }
}

/// Longest printed function name in a chain.
const NAME_MAX: usize = 110;

/// Report of [`stack::analyse`] and the stack gate.
fn stack_depth(elf: &str, data: &[u8]) -> Result<(), String> {
    let r = stack::analyse(data).map_err(|e| format!("{elf}: {e:?}"))?;
    let kib = |b: u64| {
        let tenths = (b * 10 + 512) / 1024;
        format!("{}.{} KiB", tenths / 10, tenths % 10)
    };
    for c in r.chains.iter().take(5) {
        println!(
            "  {:>6} B  {} B {}",
            c.depth,
            c.frames[0].frame,
            short(&c.frames[0].name)
        );
        for f in &c.frames[1..] {
            println!("  {:>6}      <- {} B {}", "", f.frame, short(&f.name));
        }
    }
    if !r.recursive.is_empty() {
        println!("  recursion cut at {} functions", r.recursive.len());
    }
    let need = stack::required(r.deepest());
    println!(
        "  stack: deepest direct chain {}, needed {} (+{} % + {} B interrupts), available {}",
        kib(r.deepest()),
        kib(need),
        stack::MARGIN_PERCENT,
        stack::IRQ_RESERVE,
        kib(r.stack)
    );
    if need <= r.stack {
        Ok(())
    } else {
        Err(format!(
            "{elf}: stack may overflow ({} > {})",
            kib(need),
            kib(r.stack)
        ))
    }
}

fn short(name: &str) -> String {
    if name.chars().count() <= NAME_MAX {
        name.to_owned()
    } else {
        let s: String = name.chars().take(NAME_MAX).collect();
        format!("{s}…")
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
