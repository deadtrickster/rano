//! What the load-time probe actually costs, on the shipped example plugins and on a hook that
//! never finishes. A measurement, not a gate: it prints the figures a commit message quotes, and
//! asserts only counts - the wall clock is printed, never judged, because this box is not idle.
//!
//! Run it with:
//!
//! ```text
//! CARGO_TARGET_DIR=/build/target-plprobe cargo test --test plugin_probe_cost -- --ignored --nocapture
//! ```

use std::path::PathBuf;
use std::time::{Duration, Instant};

use rano::plugin::{Capabilities, HOOK_FUEL, Plugin, SLOW_RATE};

/// The worst of `tries` runs: contention only ever adds to a figure, so the worst is the number
/// a reader on a loaded machine would see, and the ones near it say how stable it is.
fn worst_of(tries: usize, mut f: impl FnMut() -> Vec<String>) -> (Duration, Vec<String>) {
    let mut worst = Duration::ZERO;
    let mut got = Vec::new();
    for _ in 0..tries {
        let t = Instant::now();
        got = f();
        let took = t.elapsed();
        if took > worst {
            worst = took;
        }
    }
    (worst, got)
}

fn lines(p: &Plugin) -> Vec<String> {
    p.probe().iter().map(|x| x.line()).collect()
}

#[test]
#[ignore = "a measurement of the probe's cost, not a gate assertion"]
fn measure_the_probe() {
    // A hook that never returns. The claim this backs is that the probe cannot hang startup, and
    // what bounds it is fuel: the same budget a real call gets, and no import that can block.
    // The assertion is a count - the whole budget burnt, then the trap - and the printed wall
    // time is what that count costs in practice.
    let hung = Plugin::from_bytes(
        &wat::parse_str(
            r#"(module
            (memory (export "memory") 4)
            (func (export "rano_abi") (result i32) i32.const 1)
            (func (export "rano_alloc") (param i32) (result i32) i32.const 1024)
            (func (export "on_save") (param i32 i32) (result i32) (loop $l (br $l)) (i32.const -1)))"#,
        )
        .unwrap(),
        PathBuf::from("hung.wasm"),
    )
    .unwrap();
    let (took, got) = worst_of(5, || lines(&hung));
    let rate = hung.probe()[0].cost.expect("the guest ran").ms_per_mib();
    println!("HUNG worst={took:?} rate={rate:.0} ms/MiB against the {SLOW_RATE} threshold");
    println!("  {}", got[0]);
    assert_eq!(
        hung.last_fuel(),
        HOOK_FUEL,
        "the probe's call was cut off by the fuel cap, not by a clock"
    );
    assert!(
        got[0].contains("trapped") && got[0].contains(&format!("fuel {}", HOOK_FUEL)),
        "a hook that never finishes is reported as trapping, with the whole budget: {}",
        got[0]
    );

    for (name, wasm, caps) in [
        (
            "upper",
            &include_bytes!("../examples/plugin-upper/plugin.wasm")[..],
            Capabilities::default(),
        ),
        (
            "stl",
            &include_bytes!("../examples/plugin-stl/plugin.wasm")[..],
            Capabilities {
                read_file: true,
                ..Default::default()
            },
        ),
        (
            "pdf",
            &include_bytes!("../examples/plugin-pdf/plugin.wasm")[..],
            Capabilities {
                convert_page: true,
                ..Default::default()
            },
        ),
    ] {
        let p = Plugin::from_bytes_with(wasm, PathBuf::from(format!("{name}.wasm")), caps).unwrap();
        let (took, got) = worst_of(5, || lines(&p));
        println!("PLUGIN {name} worst={took:?}");
        for l in &got {
            println!("  {l}");
        }
        // A provider takes a path, not a text, so the example plugins' provider hooks are not
        // probed: what is left to measure is their text hooks, and a plugin that answers only
        // providers says nothing here rather than a refusal dressed up as a measurement.
        assert!(
            got.iter().all(|l| l.contains("ms/MiB")),
            "{name}: every probed hook reports its figures: {got:?}"
        );
    }
}
