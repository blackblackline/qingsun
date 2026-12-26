use std::{
    env,
    ffi::{OsStr, OsString},
    path::Path,
    process::{Command, Output, exit},
};

struct DependencyCheck {
    package: &'static str,
    feature_tree: bool,
    forbidden: &'static [&'static str],
    reason: &'static str,
}

fn main() {
    if let Err(message) = run() {
        eprintln!("xtask: {message}");
        exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut arguments = env::args().skip(1);

    match arguments.next().as_deref() {
        Some("check-deps") if arguments.next().is_none() => check_deps(),
        Some("check-deps") => Err("check-deps does not accept arguments".to_owned()),
        Some(command) => Err(format!(
            "unknown command `{command}`; expected `check-deps`"
        )),
        None => Err("missing command; usage: cargo xtask check-deps".to_owned()),
    }
}

fn check_deps() -> Result<(), String> {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or_else(|| "xtask manifest directory has no workspace parent".to_owned())?;
    let cargo = env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let checks = [
        // The UI crate must never gain a GPU path. The whole reason the project
        // moved off egui is that a GL/DX context maps the vendor driver into the
        // process: on the development machine `amdxc64.dll` alone was 135 MB.
        // Slint's software renderer avoids that entirely, so any of these names
        // appearing in the UI tree means the memory saving has been lost.
        DependencyCheck {
            package: "apiclient-ui",
            feature_tree: true,
            forbidden: &[
                "wgpu",
                "glow",
                "glutin",
                "renderer-femtovg",
                "renderer-skia",
            ],
            reason: "the UI must stay on Slint's software renderer (no GPU context)",
        },
        DependencyCheck {
            package: "rquickjs-core",
            feature_tree: true,
            forbidden: &["rust-alloc", "allocator", "parallel"],
            reason: "custom allocators disable QuickJS memory limits; parallel is forbidden",
        },
        DependencyCheck {
            package: "apiclient-core",
            feature_tree: false,
            forbidden: &["slint", "egui", "eframe", "wgpu"],
            reason: "apiclient-core must remain UI-independent",
        },
    ];
    let mut violations = Vec::new();

    for check in checks {
        let output = cargo_tree(
            cargo.as_os_str(),
            workspace_root,
            check.package,
            check.feature_tree,
        )?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        if !output.status.success() {
            return Err(format!(
                "cargo tree -p {} failed with {}{}",
                check.package,
                output.status,
                format_stderr(&stderr)
            ));
        }

        for hit in find_violations(&stdout, check.forbidden) {
            violations.push(format!(
                "{hit} in the `{}` dependency tree ({})",
                check.package, check.reason
            ));
        }
    }

    if violations.is_empty() {
        println!("check-deps: all dependency policies passed");
        return Ok(());
    }

    for violation in &violations {
        eprintln!("dependency policy violation: {violation}");
    }
    Err(format!(
        "check-deps found {} forbidden dependency/feature(s)",
        violations.len()
    ))
}

/// Pure policy evaluation: one entry per forbidden name that appears as a whole
/// `cargo tree` token, carrying the first matching line for diagnostics.
fn find_violations(stdout: &str, forbidden: &[&str]) -> Vec<String> {
    let mut violations = Vec::new();

    for &name in forbidden {
        if let Some(line) = stdout.lines().find(|line| contains_token(line, name)) {
            violations.push(format!("`{name}`: {}", line.trim()));
        }
    }

    violations
}

fn cargo_tree(
    cargo: &OsStr,
    workspace_root: &Path,
    package: &str,
    feature_tree: bool,
) -> Result<Output, String> {
    let mut command = Command::new(cargo);
    command
        .current_dir(workspace_root)
        .args(["tree", "--locked"]);

    if feature_tree {
        command.arg("-e").arg("features");
    }

    command
        .arg("-p")
        .arg(package)
        .output()
        .map_err(|error| format!("could not run cargo tree -p {package}: {error}"))
}

fn contains_token(line: &str, expected: &str) -> bool {
    line.split(|character: char| {
        !(character.is_ascii_alphanumeric() || character == '_' || character == '-')
    })
    .any(|token| token == expected)
}

fn format_stderr(stderr: &str) -> String {
    let message = stderr.trim();
    if message.is_empty() {
        String::new()
    } else {
        format!(": {message}")
    }
}

#[cfg(test)]
mod tests {
    use super::{contains_token, find_violations};

    #[test]
    fn token_matching_avoids_substring_false_positives() {
        assert!(contains_token("│   ├── wgpu v27.0.0", "wgpu"));
        assert!(contains_token(
            "rquickjs-core feature \"rust-alloc\"",
            "rust-alloc"
        ));
        assert!(!contains_token("egui-wgpu v0.37.0", "wgpu"));
        assert!(!contains_token("allocator-api2 v0.2.0", "allocator"));
    }

    #[test]
    fn find_violations_reports_a_forbidden_dependency() {
        let stdout = "\
apiclient-gui v0.1.0
├── eframe v0.37.0
│   ├── egui v0.37.0
│   └── wgpu v27.0.0
└── egui v0.37.0";

        let violations = find_violations(stdout, &["wgpu"]);
        assert_eq!(violations.len(), 1);
        assert!(violations[0].contains("`wgpu`"));
        assert!(violations[0].contains("wgpu v27.0.0"));
    }

    #[test]
    fn find_violations_accepts_a_clean_tree() {
        let stdout = "\
apiclient-gui v0.1.0
├── eframe v0.37.0
│   └── glow v0.16.0
└── egui v0.37.0";

        assert!(find_violations(stdout, &["wgpu", "parallel"]).is_empty());
    }

    #[test]
    fn find_violations_reports_every_hit() {
        let stdout = "\
rquickjs-core v0.15.0
├── rquickjs-core feature \"rust-alloc\"
├── rquickjs-core feature \"allocator\"
└── rquickjs-core feature \"parallel\"";

        let violations = find_violations(stdout, &["rust-alloc", "allocator", "parallel"]);
        assert_eq!(violations.len(), 3);
        assert!(violations[0].contains("rust-alloc"));
        assert!(violations[1].contains("allocator"));
        assert!(violations[2].contains("parallel"));
    }

    #[test]
    fn find_violations_ignores_egui_wgpu_false_positive() {
        let stdout = "\
apiclient-gui v0.1.0
└── eframe v0.37.0
    └── egui-wgpu v0.37.0";

        assert!(find_violations(stdout, &["wgpu"]).is_empty());
    }

    #[test]
    fn find_violations_ignores_allocator_api2_false_positive() {
        let stdout = "\
rquickjs-core v0.15.0
└── allocator-api2 v0.2.0";

        assert!(find_violations(stdout, &["allocator"]).is_empty());
    }
}
