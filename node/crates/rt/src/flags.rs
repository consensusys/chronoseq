//! Command-line flags in the style `-name value` or `-name=value`.

use std::collections::HashMap;

pub struct Flags {
    vals: HashMap<String, String>,
}

impl Flags {
    /// Parses the process arguments. `spec` lists every flag with its default and its
    /// help text; a flag whose default is "false" or "true" needs no value.
    pub fn parse(usage: &str, spec: &[(&str, &str, &str)]) -> Flags {
        let mut vals: HashMap<String, String> = spec.iter().map(|(n, d, _)| (n.to_string(), d.to_string())).collect();
        let help = || {
            let mut s = format!("usage: {}\n", usage);
            for (n, d, h) in spec {
                s += &format!("  -{:<12} {} (default {:?})\n", n, h, d);
            }
            s
        };
        let args: Vec<String> = std::env::args().skip(1).collect();
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            if !a.starts_with('-') {
                eprintln!("unexpected argument {}\n{}", a, help());
                std::process::exit(2);
            }
            let a = a.trim_start_matches('-');
            let (name, mut val) = match a.split_once('=') {
                Some((n, v)) => (n.to_string(), Some(v.to_string())),
                None => (a.to_string(), None),
            };
            if name == "h" || name == "help" {
                print!("{}", help());
                std::process::exit(0);
            }
            let def = match spec.iter().find(|(n, _, _)| *n == name) {
                Some((_, d, _)) => *d,
                None => {
                    eprintln!("unknown flag -{}\n{}", name, help());
                    std::process::exit(2);
                }
            };
            if val.is_none() {
                if def == "false" || def == "true" {
                    val = Some("true".to_string());
                } else {
                    i += 1;
                    if i >= args.len() {
                        eprintln!("flag -{} needs a value\n{}", name, help());
                        std::process::exit(2);
                    }
                    val = Some(args[i].clone());
                }
            }
            vals.insert(name, val.unwrap());
            i += 1;
        }
        Flags { vals }
    }

    pub fn str(&self, name: &str) -> &str {
        &self.vals[name]
    }

    pub fn get<T: std::str::FromStr>(&self, name: &str) -> T {
        match self.vals[name].parse() {
            Ok(v) => v,
            Err(_) => {
                eprintln!("invalid value {:?} for -{}", self.vals[name], name);
                std::process::exit(2);
            }
        }
    }
}
