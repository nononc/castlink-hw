//! 仓库内的维护命令。
//!
//! - `architecture`：检查工作区的依赖图与各 crate 的源码是否符合架构规则。
//! - `coverage`：以插桩在本机运行全部用例，按 crate 列出行覆盖率，任何一个 crate 低于下限时以失败结束；
//!   加上 `--lines` 时另逐个文件列出没有执行过的行。
//! - `freestanding`：列出必须能编译到裸机目标的 crate，每行一个。
//! - `notices`：核对 `THIRD_PARTY_NOTICES.md` 中的依赖表与 `Cargo.lock` 一致、各依赖的许可在允许之列；
//!   加上 `--table` 时改为打印依据 `Cargo.lock` 生成的依赖表。

mod coverage;
mod licenses;
mod rules;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use rules::{rule_for, Layer, PROTOCOL_WORDS, TEST_SUPPORT, UNSAFE_ALLOWED, UNTRUSTED_INPUT_LINTS};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DependencyKind {
    /// 正式依赖与构建依赖。
    Normal,
    /// 仅测试使用的依赖。
    Dev,
}

#[derive(Debug)]
struct Dependency {
    name: String,
    kind: DependencyKind,
}

#[derive(Debug)]
struct Package {
    name: String,
    directory: PathBuf,
    dependencies: Vec<Dependency>,
}

fn main() -> ExitCode {
    let command = std::env::args().nth(1);
    let packages = match workspace_packages() {
        Ok(packages) => packages,
        Err(message) => {
            eprintln!("xtask：{message}");
            return ExitCode::from(2);
        }
    };
    match command.as_deref() {
        Some("architecture") => {
            let mut violations = dependency_violations(&packages);
            violations.extend(neutrality_violations(&packages));
            violations.extend(unsafe_violations(&packages));
            violations.extend(untrusted_input_violations(&packages));
            if violations.is_empty() {
                println!("架构检查通过：{} 个 crate", packages.len());
                ExitCode::SUCCESS
            } else {
                for violation in &violations {
                    eprintln!("{violation}");
                }
                eprintln!("架构检查未通过：{} 处", violations.len());
                ExitCode::FAILURE
            }
        }
        Some("freestanding") => {
            for name in freestanding(&packages) {
                println!("{name}");
            }
            ExitCode::SUCCESS
        }
        Some("notices") => notices(std::env::args().nth(2).as_deref() == Some("--table")),
        Some("coverage") => coverage(std::env::args().nth(2).as_deref() == Some("--lines")),
        _ => {
            eprintln!(
                "用法：xtask <architecture|coverage [--lines]|freestanding|notices [--table]>"
            );
            ExitCode::from(2)
        }
    }
}

/// 度量测试覆盖率并与下限比较。`listing` 为真时另逐个文件列出没有执行过的行。
fn coverage(listing: bool) -> ExitCode {
    let measured = std::env::current_dir()
        .map_err(|error| format!("无法取得当前目录：{error}"))
        .and_then(|root| coverage::measure(&root, listing));
    let measured = match measured {
        Ok(measured) => measured,
        Err(message) => {
            eprintln!("xtask：{message}");
            return ExitCode::from(2);
        }
    };
    for (file, lines) in &measured.unexecuted {
        println!("{}：{}", file.display(), coverage::ranges(lines));
    }
    print!("{}", coverage::table(&measured.tallies));
    let shortfalls = coverage::shortfalls(&measured.tallies, coverage::FLOOR);
    if shortfalls.is_empty() {
        println!(
            "覆盖率检查通过：各 crate 的行覆盖率均不低于 {}%",
            coverage::FLOOR
        );
        ExitCode::SUCCESS
    } else {
        // 与上面的表写在同一处，先后不致错乱。
        for shortfall in &shortfalls {
            println!("{shortfall}");
        }
        println!("覆盖率检查未通过：{} 个 crate", shortfalls.len());
        ExitCode::FAILURE
    }
}

fn notices(print_table: bool) -> ExitCode {
    let dependencies = match cargo_metadata(&[]).and_then(|json| licenses::dependencies(&json)) {
        Ok(dependencies) => dependencies,
        Err(message) => {
            eprintln!("xtask：{message}");
            return ExitCode::from(2);
        }
    };
    if print_table {
        print!("{}", licenses::table(&dependencies));
        return ExitCode::SUCCESS;
    }
    let notices = match fs::read_to_string(licenses::NOTICES) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("xtask：无法读取 {}：{error}", licenses::NOTICES);
            return ExitCode::from(2);
        }
    };
    let violations = licenses::violations(&dependencies, &notices);
    if violations.is_empty() {
        println!("第三方声明核对通过：{} 个依赖", dependencies.len());
        ExitCode::SUCCESS
    } else {
        for violation in &violations {
            eprintln!("{violation}");
        }
        eprintln!("第三方声明核对未通过：{} 处", violations.len());
        ExitCode::FAILURE
    }
}

/// 运行 `cargo metadata`，返回它的输出。
fn cargo_metadata(extra: &[&str]) -> Result<Vec<u8>, String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--locked"])
        .args(extra)
        .output()
        .map_err(|error| format!("无法运行 cargo metadata：{error}"))?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata 失败：{}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

fn workspace_packages() -> Result<Vec<Package>, String> {
    parse_metadata(&cargo_metadata(&["--no-deps"])?)
}

fn parse_metadata(json: &[u8]) -> Result<Vec<Package>, String> {
    let malformed = || "cargo metadata 的输出不符合预期".to_owned();
    let root: serde_json::Value = serde_json::from_slice(json)
        .map_err(|error| format!("无法解析 cargo metadata：{error}"))?;
    let mut packages = Vec::new();
    for package in root["packages"].as_array().ok_or_else(malformed)? {
        let name = package["name"].as_str().ok_or_else(malformed)?;
        let manifest = package["manifest_path"].as_str().ok_or_else(malformed)?;
        let directory = Path::new(manifest)
            .parent()
            .ok_or_else(malformed)?
            .to_path_buf();
        let mut dependencies = Vec::new();
        for dependency in package["dependencies"].as_array().ok_or_else(malformed)? {
            dependencies.push(Dependency {
                name: dependency["name"]
                    .as_str()
                    .ok_or_else(malformed)?
                    .to_owned(),
                kind: match dependency["kind"].as_str() {
                    Some("dev") => DependencyKind::Dev,
                    _ => DependencyKind::Normal,
                },
            });
        }
        packages.push(Package {
            name: name.to_owned(),
            directory,
            dependencies,
        });
    }
    Ok(packages)
}

/// 依赖图中违反规则之处：未登记的 crate，以及规则不允许的工作区内依赖。
fn dependency_violations(packages: &[Package]) -> Vec<String> {
    let members: BTreeSet<&str> = packages
        .iter()
        .map(|package| package.name.as_str())
        .collect();
    let mut violations = Vec::new();
    for package in packages {
        let Some(rule) = rule_for(&package.name) else {
            violations.push(format!(
                "{}：未在架构规则中登记（xtask/src/rules.rs）",
                package.name
            ));
            continue;
        };
        for dependency in &package.dependencies {
            if !members.contains(dependency.name.as_str()) {
                continue;
            }
            let allowed = rule
                .may_use
                .iter()
                .any(|entry| rules::matches(entry, &dependency.name))
                || (dependency.kind == DependencyKind::Dev
                    && TEST_SUPPORT.contains(&dependency.name.as_str()));
            if !allowed {
                violations.push(format!("{}：不得依赖 {}", package.name, dependency.name));
            }
        }
    }
    violations
}

/// 中立 crate 的源码中出现协议名字之处。
fn neutrality_violations(packages: &[Package]) -> Vec<String> {
    let mut violations = Vec::new();
    for package in packages {
        if !rule_for(&package.name).is_some_and(|rule| rule.neutral) {
            continue;
        }
        let mut files = Vec::new();
        collect_sources(&package.directory.join("src"), &mut files);
        files.sort();
        for file in files {
            let Ok(text) = fs::read_to_string(&file) else {
                continue;
            };
            for (index, line) in text.lines().enumerate() {
                let lowered = line.to_lowercase();
                if let Some(word) = PROTOCOL_WORDS.iter().find(|word| lowered.contains(**word)) {
                    violations.push(format!(
                        "{}:{}：{} 是中立的 crate，源码中不得出现协议名「{}」",
                        file.display(),
                        index + 1,
                        package.name,
                        word
                    ));
                }
            }
        }
    }
    violations
}

/// 未获准的 crate 中使用不安全代码之处。源码、用例、示例与基准都在检查范围内。
fn unsafe_violations(packages: &[Package]) -> Vec<String> {
    // 关键字分两段写出，本文件因此不会命中自身。
    let keyword = ["un", "safe"].concat();
    let mut violations = Vec::new();
    for package in packages {
        if UNSAFE_ALLOWED.contains(&package.name.as_str()) {
            continue;
        }
        let mut files = Vec::new();
        for directory in ["src", "tests", "examples", "benches"] {
            collect_sources(&package.directory.join(directory), &mut files);
        }
        files.sort();
        for file in files {
            let Ok(text) = fs::read_to_string(&file) else {
                continue;
            };
            for (index, line) in text.lines().enumerate() {
                if contains_word(line, &keyword) {
                    violations.push(format!(
                        "{}:{}：{} 未获准使用不安全代码",
                        file.display(),
                        index + 1,
                        package.name
                    ));
                }
            }
        }
    }
    violations
}

/// 解析对端数据的 crate 必须写在 `src/lib.rs` 中的属性。
fn untrusted_input_attribute() -> String {
    format!(
        "#![cfg_attr(not(test), deny({}))]",
        UNTRUSTED_INPUT_LINTS.join(", ")
    )
}

/// 解析对端数据的 crate 中，`src/lib.rs` 未写明 [`untrusted_input_attribute`] 的。
fn untrusted_input_violations(packages: &[Package]) -> Vec<String> {
    let without_whitespace =
        |text: &str| -> String { text.chars().filter(|c| !c.is_whitespace()).collect() };
    let attribute = untrusted_input_attribute();
    let wanted = without_whitespace(&attribute);
    let mut violations = Vec::new();
    for package in packages {
        if !rule_for(&package.name).is_some_and(|rule| rule.untrusted_input) {
            continue;
        }
        let root = package.directory.join("src/lib.rs");
        let declared =
            fs::read_to_string(&root).is_ok_and(|text| without_whitespace(&text).contains(&wanted));
        if !declared {
            violations.push(format!(
                "{}：{} 解析对端发来的数据，必须写明 {}",
                root.display(),
                package.name,
                attribute
            ));
        }
    }
    violations
}

/// `word` 是否作为独立的标识符出现在 `line` 中。
fn contains_word(line: &str, word: &str) -> bool {
    let is_identifier = |character: char| character.is_alphanumeric() || character == '_';
    line.match_indices(word).any(|(start, _)| {
        let before = line[..start].chars().next_back();
        let after = line[start + word.len()..].chars().next();
        !before.is_some_and(is_identifier) && !after.is_some_and(is_identifier)
    })
}

fn collect_sources(directory: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_sources(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

fn freestanding(packages: &[Package]) -> Vec<&str> {
    packages
        .iter()
        .filter(|package| rule_for(&package.name).is_some_and(|rule| rule.layer == Layer::Core))
        .map(|package| package.name.as_str())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(name: &str, dependencies: &[(&str, DependencyKind)]) -> Package {
        Package {
            name: name.to_owned(),
            directory: PathBuf::from("/nonexistent").join(name),
            dependencies: dependencies
                .iter()
                .map(|(name, kind)| Dependency {
                    name: (*name).to_owned(),
                    kind: *kind,
                })
                .collect(),
        }
    }

    use DependencyKind::{Dev, Normal};

    #[test]
    fn a_layout_that_follows_the_rules_passes() {
        let packages = [
            package("box-types", &[("bytes", Normal)]),
            package("box-model", &[("box-types", Normal)]),
            package(
                "proto-alpha",
                &[
                    ("box-types", Normal),
                    ("box-model", Normal),
                    ("box-sim", Dev),
                ],
            ),
            package("link-wire", &[("box-types", Normal)]),
            package("box-sim", &[("box-types", Normal), ("box-budget", Dev)]),
            package("box-budget", &[]),
            package(
                "box-runtime",
                &[("proto-alpha", Normal), ("link-wire", Normal)],
            ),
        ];
        assert_eq!(dependency_violations(&packages), Vec::<String>::new());
    }

    #[test]
    fn protocols_may_not_depend_on_each_other() {
        let packages = [
            package("proto-alpha", &[("proto-beta", Normal)]),
            package("proto-beta", &[]),
        ];
        assert_eq!(
            dependency_violations(&packages),
            ["proto-alpha：不得依赖 proto-beta"]
        );
    }

    #[test]
    fn protocols_and_links_may_not_depend_on_each_other() {
        let packages = [
            package("proto-alpha", &[("link-wire", Normal)]),
            package("link-wire", &[("proto-alpha", Normal)]),
        ];
        assert_eq!(
            dependency_violations(&packages),
            [
                "proto-alpha：不得依赖 link-wire",
                "link-wire：不得依赖 proto-alpha"
            ]
        );
    }

    #[test]
    fn the_core_may_not_depend_on_adapters_or_simulation() {
        let packages = [
            package(
                "box-session",
                &[("adapters-linux", Normal), ("box-sim", Normal)],
            ),
            package("adapters-linux", &[]),
            package("box-sim", &[]),
        ];
        assert_eq!(
            dependency_violations(&packages),
            [
                "box-session：不得依赖 adapters-linux",
                "box-session：不得依赖 box-sim"
            ]
        );
    }

    #[test]
    fn the_shipped_binary_may_not_link_the_simulation() {
        let packages = [
            package("castlink-box", &[("box-sim", Normal)]),
            package("castlink-box-lab", &[("box-sim", Normal)]),
            package("box-sim", &[]),
        ];
        assert_eq!(
            dependency_violations(&packages),
            ["castlink-box：不得依赖 box-sim"]
        );
    }

    #[test]
    fn an_unregistered_crate_is_reported() {
        let packages = [package("shortcut", &[])];
        assert_eq!(
            dependency_violations(&packages),
            ["shortcut：未在架构规则中登记（xtask/src/rules.rs）"]
        );
    }

    #[test]
    fn only_core_crates_are_listed_as_freestanding() {
        let packages = [
            package("box-types", &[]),
            package("proto-alpha", &[]),
            package("box-sim", &[]),
            package("xtask", &[]),
        ];
        assert_eq!(freestanding(&packages), ["box-types", "proto-alpha"]);
    }

    #[test]
    fn protocol_names_in_a_neutral_crate_are_reported() {
        let directory = std::env::temp_dir().join(format!("xtask-neutral-{}", std::process::id()));
        let source = directory.join("src");
        fs::create_dir_all(&source).expect("创建临时目录");
        fs::write(
            source.join("lib.rs"),
            "pub fn plan() {}\n// 对 EasyConn 的接收端另作处理\n",
        )
        .expect("写入临时文件");
        let neutral = Package {
            name: "box-session".to_owned(),
            directory: directory.clone(),
            dependencies: Vec::new(),
        };
        let protocol = Package {
            name: "proto-alpha".to_owned(),
            directory: directory.clone(),
            dependencies: Vec::new(),
        };

        let violations = neutrality_violations(&[neutral, protocol]);
        fs::remove_dir_all(&directory).expect("删除临时目录");

        assert_eq!(violations.len(), 1);
        assert!(violations[0].contains("lib.rs:2"));
        assert!(violations[0].contains("easyconn"));
    }

    #[test]
    fn the_keyword_is_matched_only_as_a_whole_identifier() {
        let keyword = ["un", "safe"].concat();
        assert!(contains_word(
            &format!("    {keyword} {{ read(pointer) }}"),
            &keyword
        ));
        assert!(contains_word(
            &format!("{keyword} impl Marker for Type {{}}"),
            &keyword
        ));
        assert!(!contains_word(
            &format!("#![forbid({keyword}_code)]"),
            &keyword
        ));
        assert!(!contains_word(&format!("let {keyword}ty = 1;"), &keyword));
        assert!(!contains_word("let safe = true;", &keyword));
    }

    #[test]
    fn unsafe_code_outside_the_permitted_crates_is_reported() {
        let keyword = ["un", "safe"].concat();
        let directory = std::env::temp_dir().join(format!("xtask-keyword-{}", std::process::id()));
        fs::create_dir_all(directory.join("src")).expect("创建临时目录");
        fs::create_dir_all(directory.join("tests")).expect("创建临时目录");
        fs::write(directory.join("src/lib.rs"), "pub fn value() -> u8 { 1 }\n")
            .expect("写入临时文件");
        fs::write(
            directory.join("tests/case.rs"),
            format!("fn read(pointer: *const u8) -> u8 {{\n    {keyword} {{ *pointer }}\n}}\n"),
        )
        .expect("写入临时文件");
        let restricted = Package {
            name: "box-types".to_owned(),
            directory: directory.clone(),
            dependencies: Vec::new(),
        };
        let permitted = Package {
            name: "box-budget".to_owned(),
            directory: directory.clone(),
            dependencies: Vec::new(),
        };

        let violations = unsafe_violations(&[restricted, permitted]);
        fs::remove_dir_all(&directory).expect("删除临时目录");

        assert_eq!(violations.len(), 1);
        assert!(violations[0].contains("case.rs:2"));
        assert!(violations[0].contains("box-types"));
    }

    #[test]
    fn a_parser_crate_without_the_panic_free_lints_is_reported() {
        let directory = std::env::temp_dir().join(format!("xtask-lints-{}", std::process::id()));
        let hardened = directory.join("hardened/src");
        let bare = directory.join("bare/src");
        fs::create_dir_all(&hardened).expect("创建临时目录");
        fs::create_dir_all(&bare).expect("创建临时目录");
        // 属性被格式化工具折成多行时同样有效。
        let folded = untrusted_input_attribute().replace(", ", ",\n    ");
        fs::write(hardened.join("lib.rs"), format!("#![no_std]\n{folded}\n"))
            .expect("写入临时文件");
        fs::write(bare.join("lib.rs"), "#![no_std]\n").expect("写入临时文件");
        let at = |name: &str, folder: &str| Package {
            name: name.to_owned(),
            directory: directory.join(folder),
            dependencies: Vec::new(),
        };

        let violations = untrusted_input_violations(&[
            at("proto-alpha", "hardened"),
            at("link-wire", "bare"),
            at("box-types", "bare"),
        ]);
        fs::remove_dir_all(&directory).expect("删除临时目录");

        assert_eq!(violations.len(), 1);
        assert!(violations[0].contains("link-wire"));
        assert!(violations[0].contains("clippy::indexing_slicing"));
    }

    #[test]
    fn metadata_is_read_into_packages() {
        let json = br#"{"packages":[{"name":"box-sim","manifest_path":"/w/crates/box-sim/Cargo.toml",
            "dependencies":[{"name":"box-types","kind":null},{"name":"box-budget","kind":"dev"}]}]}"#;
        let packages = parse_metadata(json).expect("解析成功");
        assert_eq!(packages.len(), 1);
        assert_eq!(packages[0].name, "box-sim");
        assert_eq!(packages[0].directory, Path::new("/w/crates/box-sim"));
        assert_eq!(packages[0].dependencies[0].kind, Normal);
        assert_eq!(packages[0].dependencies[1].kind, Dev);
    }
}
