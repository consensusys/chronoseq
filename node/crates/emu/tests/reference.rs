//! With the cost table of the Go implementation and in reference mode, the emulation
//! reproduces rows that the Go implementation wrote, column for column (tests/vectors;
//! PORT_CHECK.md describes the comparison of all its runs).

use chronoseq_emu::experiments::{cases, run_case, HEADER};
use chronoseq_emu::{set_cost_table, set_reference_mode, CostTable};
use std::collections::BTreeMap;

#[test]
fn rows_of_the_go_implementation() {
    let dir = format!("{}/tests/vectors", env!("CARGO_MANIFEST_DIR"));
    let table = CostTable::from_csv(&std::fs::read_to_string(format!("{}/bench_go.csv", dir)).unwrap()).unwrap();
    assert!(set_cost_table(table));
    set_reference_mode(true);
    let mut checked = 0;
    for line in std::fs::read_to_string(format!("{}/go_rows.txt", dir)).unwrap().lines() {
        if line.starts_with('#') {
            continue;
        }
        let want: BTreeMap<&str, &str> = line.split(' ').map(|kv| kv.split_once('=').unwrap()).collect();
        let (name, seed) = (want["exp"], want["seed"].parse::<usize>().unwrap());
        // "extra" holds an '=' itself (A=1): split_once keeps it whole
        let case = cases(name)
            .unwrap()
            .into_iter()
            .find(|c| c.mode == want["mode"] && c.extra == want["extra"] && c.p.n.to_string() == want["n"] && (c.p.byz_count.to_string() == want["f"]) && chronoseq_gorand::format_g(c.p.load_tps, 7) == want["load"])
            .unwrap_or_else(|| panic!("no case for {}", line));
        let (row, extra) = run_case(name, &case, seed);
        let mut got: BTreeMap<String, String> = HEADER.iter().map(|h| h.to_string()).zip(row).collect();
        got.remove("wall_s");
        for (k, v) in extra {
            got.insert(k, chronoseq_gorand::format_g(v, 7));
        }
        for (k, v) in &want {
            assert_eq!(got.get(*k).map(|s| s.as_str()), Some(*v), "{} of {}", k, line);
        }
        assert_eq!(got.len(), want.len(), "columns of {}", line);
        checked += 1;
    }
    assert_eq!(checked, 10);
}
