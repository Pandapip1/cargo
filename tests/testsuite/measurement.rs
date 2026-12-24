use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::OnceLock;

use crate::prelude::*;
use cargo_test_support::registry::Package;
use cargo_test_support::{basic_manifest, paths, project, str};

static MEASUREMENT_RUSTC: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
static MEASUREMENT_RUSTDOC: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

fn wrapper(built: &OnceLock<Mutex<Option<PathBuf>>>, name: &str, main: &str) -> PathBuf {
    let mut lock = built.get_or_init(|| Default::default()).lock().unwrap();
    if let Some(path) = &*lock {
        return path.clone();
    }
    let p = project()
        .at(paths::global_root().join(name))
        .file("Cargo.toml", &basic_manifest(name, "1.0.0"))
        .file("src/main.rs", main)
        .build();
    p.cargo("build").run();
    let path = p.bin(name);
    *lock = Some(path.clone());
    path
}

fn measurement_rustc() -> PathBuf {
    wrapper(
        &MEASUREMENT_RUSTC,
        "rustc-measurement-wrapper",
        r#"
            use std::io::{BufRead, BufReader};
            use std::process::{Command, Stdio};

            const INTERFACE_EMIT: &str = "--emit=measurement-interface,dep-info";

            fn main() {
                let args: Vec<String> = std::env::args()
                    .skip(1)
                    .flat_map(|arg| match arg.strip_prefix('@') {
                        Some(path) => std::fs::read_to_string(path)
                            .unwrap()
                            .lines()
                            .map(String::from)
                            .collect(),
                        None => vec![arg],
                    })
                    .collect();
                let (rustc, rest) = args.split_first().unwrap();
                let crate_name = rest
                    .iter()
                    .position(|arg| arg == "--crate-name")
                    .map(|i| rest[i + 1].as_str())
                    .unwrap_or_default();
                let interface = rest.iter().any(|arg| arg == INTERFACE_EMIT);
                let mut forwarded: Vec<String> = if crate_name.is_empty() {
                    Vec::new()
                } else {
                    ["--check-cfg", "cfg(measurement_interface)"].map(String::from).to_vec()
                };
                let mut it = rest.iter();
                while let Some(arg) = it.next() {
                    match arg.as_str() {
                        "-Z" | "--extern" => {
                            let value = it.next().unwrap();
                            if value != "unstable-options"
                                && !value.starts_with("measurement,")
                                && !value.starts_with("measurement-workspace=")
                            {
                                forwarded.extend([arg.clone(), value.clone()]);
                            }
                        }
                        INTERFACE_EMIT => forwarded.extend(
                            ["--emit=dep-info,link", "--cfg", "measurement_interface"]
                                .map(String::from),
                        ),
                        "proc-macro" if interface => forwarded.push("rlib".to_string()),
                        _ => forwarded.push(arg.clone()),
                    }
                }
                let exports = std::env::var("MEASUREMENT_TEST_EXPORTS").unwrap_or_default();
                let provided: Vec<String> = exports
                    .split(',')
                    .filter_map(|entry| entry.split_once('='))
                    .filter(|(name, _)| *name == crate_name)
                    .map(|(_, provider)| format!("\"{provider}\""))
                    .collect();
                let mut child = Command::new(rustc)
                    .args(&forwarded)
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                let stderr = BufReader::new(child.stderr.take().unwrap());
                for line in stderr.lines() {
                    let line = line.unwrap();
                    match line.strip_suffix('}') {
                        Some(object)
                            if !interface
                                && !provided.is_empty()
                                && line.starts_with('{')
                                && line.contains("\"emit\":\"link\"") =>
                        {
                            eprintln!(
                                "{object},\"measurement_exports\":[{}]}}",
                                provided.join(",")
                            )
                        }
                        _ => eprintln!("{line}"),
                    }
                }
                std::process::exit(child.wait().unwrap().code().unwrap_or(1));
            }
            "#,
    )
}

/// A `RUSTDOC` that takes `-Z measurement-workspace` (it answers cargo's probe) and runs the
/// stock rustdoc without it.
fn measurement_rustdoc() -> PathBuf {
    wrapper(
        &MEASUREMENT_RUSTDOC,
        "rustdoc-measurement-wrapper",
        r#"
            fn main() {
                let mut forwarded = Vec::new();
                let mut args = std::env::args().skip(1);
                while let Some(arg) = args.next() {
                    if arg == "-Z" {
                        let value = args.next().unwrap();
                        if !value.starts_with("measurement-workspace=") {
                            forwarded.extend([arg, value]);
                        }
                    } else {
                        forwarded.push(arg);
                    }
                }
                let status = std::process::Command::new("rustdoc")
                    .args(&forwarded)
                    .status()
                    .unwrap();
                std::process::exit(status.code().unwrap_or(1));
            }
            "#,
    )
}

fn provider_project() -> cargo_test_support::Project {
    project()
        .file(
            "Cargo.toml",
            r#"
                [package]
                name = "app"
                version = "0.0.1"
                edition = "2015"

                [dependencies]
                foo = { path = "foo" }
            "#,
        )
        .file(
            "src/main.rs",
            "extern crate foo; fn main() { assert_eq!(foo::get(), 7); }",
        )
        .file(
            "foo/Cargo.toml",
            r#"
                [package]
                name = "foo"
                version = "0.0.1"
                edition = "2015"

                [dependencies]
                prov = { path = "../prov" }
            "#,
        )
        .file(
            "foo/src/lib.rs",
            "extern crate prov; pub fn get() -> u64 { prov::work() }",
        )
        .file(
            "prov/Cargo.toml",
            r#"
                [package]
                name = "prov"
                version = "0.0.1"
                edition = "2015"

                [lib]
                proc-macro = true
            "#,
        )
        .file(
            "prov/src/lib.rs",
            r#"
                extern crate proc_macro;

                #[cfg(measurement_interface)]
                pub fn work() -> u64 { 7 }

                #[cfg(not(measurement_interface))]
                #[proc_macro]
                pub fn work(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
                    "7".parse().unwrap()
                }
            "#,
        )
        .build()
}

/// The word after `prefix` in a `[RUNNING]` line.
fn word_after(line: &str, prefix: &str) -> String {
    let start = line
        .find(prefix)
        .unwrap_or_else(|| panic!("no {prefix} in {line}"));
    line[start + prefix.len()..]
        .split([' ', '`'])
        .next()
        .unwrap()
        .to_string()
}

#[cargo_test]
fn proc_macro_without_providers_links_host_dylib() {
    let p = project()
        .file(
            "Cargo.toml",
            r#"
                [package]
                name = "foo"
                version = "0.0.1"
                edition = "2015"

                [dependencies]
                noop = { path = "noop" }
            "#,
        )
        .file(
            "src/lib.rs",
            "#[macro_use] extern crate noop; #[derive(Noop)] pub struct X;",
        )
        .file(
            "noop/Cargo.toml",
            r#"
                [package]
                name = "noop"
                version = "0.0.1"
                edition = "2015"

                [lib]
                proc-macro = true
            "#,
        )
        .file(
            "noop/src/lib.rs",
            r#"
                extern crate proc_macro;
                use proc_macro::TokenStream;

                #[proc_macro_derive(Noop)]
                pub fn noop(_input: TokenStream) -> TokenStream {
                    "".parse().unwrap()
                }
            "#,
        )
        .build();

    let graph = p
        .cargo("build --unit-graph -Zunstable-options")
        .masquerade_as_nightly_cargo(&["unit-graph"])
        .run_json();
    let units = graph["units"].as_array().unwrap();
    let index = |name: &str, mode: &str| {
        units
            .iter()
            .position(|unit| unit["target"]["name"] == name && unit["mode"] == mode)
            .unwrap_or_else(|| panic!("no {mode} unit of {name} in {graph}"))
    };
    let deps = |unit: usize| -> Vec<u64> {
        units[unit]["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|dep| dep["index"].as_u64().unwrap())
            .collect()
    };
    let host = index("noop", "build") as u64;
    let interface = index("noop", "measurement-interface");
    assert_eq!(deps(interface), [host]);
    let mut foo_deps = deps(index("foo", "build"));
    foo_deps.sort_unstable();
    let mut expected = [host, interface as u64];
    expected.sort_unstable();
    assert_eq!(foo_deps, expected);

    p.cargo("build -v")
        .with_stderr_line_without(
            &[
                "[RUNNING] `rustc --crate-name foo ",
                "--extern noop=[ROOT]/foo/target/debug/deps/",
            ],
            &[".rlib", "measurement", "unstable-options"],
        )
        .with_stderr_does_not_contain("[..]--emit=measurement-interface[..]")
        .run();

    p.cargo("build -v")
        .with_stderr_data(str![[r#"
[FRESH] noop v0.0.1 ([ROOT]/foo/noop)
[FRESH] foo v0.0.1 ([ROOT]/foo)
[FINISHED] `dev` profile [unoptimized + debuginfo] target(s) in [ELAPSED]s

"#]])
        .run();
}

#[cargo_test]
fn proc_macro_providers_give_dependents_the_interface() {
    let p = provider_project();

    p.cargo("run -v --target")
        .arg(cargo_test_support::rustc_host())
        .env("RUSTC_WRAPPER", measurement_rustc())
        .env("MEASUREMENT_TEST_EXPORTS", "prov=Cost")
        .with_stderr_line_without(
            &[
                "[RUNNING] `[..]rustc-measurement-wrapper[EXE] rustc --crate-name prov ",
                "--crate-type proc-macro --emit=dep-info,link -C prefer-dynamic ",
            ],
            &["--target"],
        )
        .with_stderr_line_without(
            &[
                "[RUNNING] `[..]rustc-measurement-wrapper[EXE] rustc --crate-name prov ",
                "--crate-type proc-macro --emit=measurement-interface,dep-info ",
                "--target [HOST_TARGET] ",
            ],
            &["prefer-dynamic", "--extern prov"],
        )
        .with_stderr_line_without(
            &[
                "[RUNNING] `[..]rustc-measurement-wrapper[EXE] rustc --crate-name foo ",
                "--extern prov=[ROOT]/foo/target/[HOST_TARGET]/debug/deps/libprov-[HASH].rlib ",
                "-Z unstable-options --extern 'measurement,noprelude:prov=[ROOT]/foo/target/debug/deps/",
            ],
            &[],
        )
        .with_stderr_line_without(
            &[
                "[RUNNING] `[..]rustc-measurement-wrapper[EXE] rustc --crate-name app ",
                "-Z unstable-options --extern 'measurement,noprelude:prov=[ROOT]/foo/target/debug/deps/",
            ],
            &["--extern prov="],
        )
        .run();

    p.cargo("build -v --target")
        .arg(cargo_test_support::rustc_host())
        .env("RUSTC_WRAPPER", measurement_rustc())
        .env("MEASUREMENT_TEST_EXPORTS", "prov=Cost")
        .with_stderr_data(str![[r#"
[FRESH] prov v0.0.1 ([ROOT]/foo/prov)
[FRESH] foo v0.0.1 ([ROOT]/foo/foo)
[FRESH] app v0.0.1 ([ROOT]/foo)
[FINISHED] `dev` profile [unoptimized + debuginfo] target(s) in [ELAPSED]s

"#]])
        .run();
}

#[cargo_test]
fn every_unit_names_the_workspace_crates() {
    let p = project()
        .file(
            "Cargo.toml",
            r#"
                [package]
                name = "foo"
                version = "0.0.1"
                edition = "2015"
                build = "build.rs"

                [dependencies]
                bar = { path = "bar" }
                baz = "1.0"
            "#,
        )
        .file("build.rs", "fn main() {}")
        .file("src/lib.rs", "pub fn f() {}")
        .file("src/main.rs", "fn main() { foo::f(); bar::g(); baz::h(); }")
        .file("bar/Cargo.toml", &basic_manifest("bar", "0.0.1"))
        .file("bar/src/lib.rs", "pub fn g() {}")
        .build();
    Package::new("baz", "1.0.0")
        .file("src/lib.rs", "pub fn h() {}")
        .publish();

    let output = p
        .cargo("build -v")
        .env("RUSTC_WRAPPER", measurement_rustc())
        .run();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let units: Vec<&str> = stderr
        .lines()
        .filter(|line| line.contains(" rustc --crate-name "))
        .collect();
    let mut members: Vec<String> = units
        .iter()
        .filter(|line| !line.contains("/registry/"))
        .map(|line| {
            format!(
                "{}={}",
                word_after(line, "--crate-name "),
                word_after(line, "-C metadata=")
            )
        })
        .collect();
    members.sort_unstable();
    assert_eq!(members.len(), 4, "{stderr}");
    let expected = format!("-Z measurement-workspace={}", members.join(","));
    assert_eq!(units.len(), 5, "{stderr}");
    for line in units {
        let unquoted = line.replace('\'', "");
        assert!(unquoted.contains(&expected), "{expected} missing in {line}");
    }
}

#[cargo_test]
fn doctests_name_the_workspace_crates() {
    let p = project()
        .file(
            "Cargo.toml",
            r#"
                [package]
                name = "foo"
                version = "0.0.1"
                edition = "2015"

                [dependencies]
                bar = { path = "bar" }
            "#,
        )
        .file(
            "src/lib.rs",
            "/// ```\n/// foo::f();\n/// ```\npub fn f() { bar::g() }",
        )
        .file("bar/Cargo.toml", &basic_manifest("bar", "0.0.1"))
        .file("bar/src/lib.rs", "pub fn g() {}")
        .build();

    let output = p
        .cargo("test -v --doc")
        .env("RUSTC_WRAPPER", measurement_rustc())
        .env("RUSTDOC", measurement_rustdoc())
        .run();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let mut members: Vec<String> = stderr
        .lines()
        .filter(|line| line.contains(" rustc --crate-name "))
        .map(|line| {
            format!(
                "{}={}",
                word_after(line, "--crate-name "),
                word_after(line, "-C metadata=")
            )
        })
        .collect();
    members.sort_unstable();
    assert_eq!(members.len(), 2, "{stderr}");
    let expected = format!("-Z measurement-workspace={}", members.join(","));
    let doctests: Vec<&str> = stderr
        .lines()
        .filter(|line| line.contains("rustdoc-measurement-wrapper") && line.contains(" --test "))
        .collect();
    assert_eq!(doctests.len(), 1, "{stderr}");
    assert!(
        doctests[0].replace('\'', "").contains(&expected),
        "{expected} missing in {}",
        doctests[0]
    );
}
