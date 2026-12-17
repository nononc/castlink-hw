//! 第三方依赖的许可：哪些许可可以接受，声明文件中的依赖表是否与实际一致。

use std::collections::BTreeSet;

use crate::rules::ALLOWED_LICENSES;

/// 第三方声明文件，相对于仓库根目录。
pub const NOTICES: &str = "THIRD_PARTY_NOTICES.md";

/// 一个第三方包。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Dependency {
    pub name: String,
    pub version: String,
    /// 包自身声明的许可表达式。没有声明时为空。
    pub license: String,
}

/// 从 `cargo metadata` 的输出中取出全部第三方包，按名称与版本排序。工作区内的包不在其中。
pub fn dependencies(json: &[u8]) -> Result<Vec<Dependency>, String> {
    let malformed = || "cargo metadata 的输出不符合预期".to_owned();
    let root: serde_json::Value = serde_json::from_slice(json)
        .map_err(|error| format!("无法解析 cargo metadata：{error}"))?;
    let mut found = Vec::new();
    for package in root["packages"].as_array().ok_or_else(malformed)? {
        // 工作区内的包没有来源。
        if package["source"].is_null() {
            continue;
        }
        found.push(Dependency {
            name: package["name"].as_str().ok_or_else(malformed)?.to_owned(),
            version: package["version"]
                .as_str()
                .ok_or_else(malformed)?
                .to_owned(),
            license: package["license"].as_str().unwrap_or_default().to_owned(),
        });
    }
    found.sort();
    Ok(found)
}

/// 许可表达式是否可以接受：按 SPDX 的写法求值，`OR` 的两侧有一侧可以接受即可，`AND` 的两侧均须可以接受。
/// 旧式写法中的 `/` 等同于 `OR`；`WITH` 之后的例外条款只放宽许可，不影响结论。
pub fn acceptable(expression: &str) -> bool {
    let spaced = expression
        .replace('(', " ( ")
        .replace(')', " ) ")
        .replace('/', " OR ");
    let tokens: Vec<&str> = spaced.split_whitespace().collect();
    let mut position = 0;
    let accepted = either(&tokens, &mut position);
    accepted == Some(true) && position == tokens.len()
}

/// `OR` 连接的若干项。表达式不合语法时返回 `None`。
fn either(tokens: &[&str], position: &mut usize) -> Option<bool> {
    let mut accepted = both(tokens, position)?;
    while tokens.get(*position) == Some(&"OR") {
        *position += 1;
        accepted |= both(tokens, position)?;
    }
    Some(accepted)
}

/// `AND` 连接的若干项。
fn both(tokens: &[&str], position: &mut usize) -> Option<bool> {
    let mut accepted = single(tokens, position)?;
    while tokens.get(*position) == Some(&"AND") {
        *position += 1;
        accepted &= single(tokens, position)?;
    }
    Some(accepted)
}

/// 一个许可（可带例外条款），或括号中的表达式。
fn single(tokens: &[&str], position: &mut usize) -> Option<bool> {
    let token = *tokens.get(*position)?;
    *position += 1;
    match token {
        "(" => {
            let accepted = either(tokens, position)?;
            (tokens.get(*position) == Some(&")")).then(|| {
                *position += 1;
                accepted
            })
        }
        ")" | "AND" | "OR" | "WITH" => None,
        license => {
            if tokens.get(*position) == Some(&"WITH") {
                tokens.get(*position + 1)?;
                *position += 2;
            }
            Some(ALLOWED_LICENSES.contains(&license))
        }
    }
}

fn row(dependency: &Dependency) -> String {
    format!(
        "| `{}` | {} | {} |",
        dependency.name, dependency.version, dependency.license
    )
}

/// 依赖表：表头之后每个包一行。
pub fn table(dependencies: &[Dependency]) -> String {
    let mut table = String::from("| 名称 | 版本 | 许可 |\n| --- | --- | --- |\n");
    for dependency in dependencies {
        table.push_str(&row(dependency));
        table.push('\n');
    }
    table
}

/// 声明文件 `notices` 与实际的依赖不符之处：许可不在允许之列的包，表中缺少的包，表中多出的行。
pub fn violations(dependencies: &[Dependency], notices: &str) -> Vec<String> {
    let listed: BTreeSet<&str> = notices
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("| `"))
        .collect();
    let mut violations = Vec::new();
    let mut expected = BTreeSet::new();
    for dependency in dependencies {
        if !acceptable(&dependency.license) {
            violations.push(format!(
                "{} {}：许可「{}」不在允许之列（{}）",
                dependency.name,
                dependency.version,
                dependency.license,
                ALLOWED_LICENSES.join("、")
            ));
        }
        let row = row(dependency);
        if !listed.contains(row.as_str()) {
            violations.push(format!("{NOTICES} 的依赖表缺少这一行：{row}"));
        }
        expected.insert(row);
    }
    for line in listed {
        if !expected.contains(line) {
            violations.push(format!("{NOTICES} 的依赖表多出这一行：{line}"));
        }
    }
    violations
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dependency(name: &str, version: &str, license: &str) -> Dependency {
        Dependency {
            name: name.to_owned(),
            version: version.to_owned(),
            license: license.to_owned(),
        }
    }

    #[test]
    fn a_single_allowed_license_is_acceptable() {
        assert!(acceptable("MIT"));
        assert!(acceptable("BSD-3-Clause"));
        assert!(!acceptable("GPL-2.0-only"));
        assert!(!acceptable("Proprietary"));
    }

    #[test]
    fn one_acceptable_side_of_an_or_is_enough() {
        assert!(acceptable("MIT OR Apache-2.0"));
        assert!(acceptable("Unlicense OR MIT"));
        assert!(acceptable("GPL-2.0-only OR MIT"));
        assert!(acceptable("MIT/Apache-2.0"));
        assert!(!acceptable("GPL-2.0-only OR LGPL-2.1-only"));
    }

    #[test]
    fn both_sides_of_an_and_must_be_acceptable() {
        assert!(acceptable("MIT AND BSD-3-Clause"));
        assert!(acceptable("(MIT OR Apache-2.0) AND Unicode-3.0"));
        assert!(!acceptable("MIT AND GPL-2.0-only"));
        assert!(!acceptable("(MIT OR Apache-2.0) AND OpenSSL"));
    }

    #[test]
    fn and_binds_tighter_than_or() {
        assert!(acceptable("GPL-2.0-only AND OpenSSL OR MIT"));
        assert!(!acceptable("GPL-2.0-only AND (OpenSSL OR MIT)"));
    }

    #[test]
    fn an_exception_clause_does_not_change_the_verdict() {
        assert!(acceptable("Apache-2.0 WITH LLVM-exception"));
        assert!(acceptable("Apache-2.0 WITH LLVM-exception OR GPL-2.0-only"));
        assert!(!acceptable("GPL-2.0-only WITH Classpath-exception-2.0"));
    }

    #[test]
    fn a_missing_or_malformed_expression_is_not_acceptable() {
        for expression in [
            "",
            "MIT OR",
            "(MIT",
            "MIT)",
            "MIT Apache-2.0",
            "OR MIT",
            "MIT WITH",
        ] {
            assert!(!acceptable(expression), "{expression:?}");
        }
    }

    #[test]
    fn third_party_packages_are_read_from_the_metadata_in_order() {
        let json = br#"{"packages":[
            {"name":"zeta","version":"1.0.0","license":"MIT","source":"registry+https://example.invalid"},
            {"name":"box-types","version":"0.1.0","license":null,"source":null},
            {"name":"alpha","version":"2.1.0","license":null,"source":"registry+https://example.invalid"},
            {"name":"alpha","version":"0.9.0","license":"MIT OR Apache-2.0","source":"registry+https://example.invalid"}]}"#;

        assert_eq!(
            dependencies(json),
            Ok(vec![
                dependency("alpha", "0.9.0", "MIT OR Apache-2.0"),
                dependency("alpha", "2.1.0", ""),
                dependency("zeta", "1.0.0", "MIT"),
            ])
        );
    }

    #[test]
    fn a_table_generated_from_the_dependencies_passes_the_check() {
        let dependencies = [
            dependency("alpha", "0.9.0", "MIT OR Apache-2.0"),
            dependency("zeta", "1.0.0", "BSD-3-Clause"),
        ];
        let notices = format!("# 第三方声明\n\n{}\n其余内容。\n", table(&dependencies));

        assert_eq!(violations(&dependencies, &notices), Vec::<String>::new());
    }

    #[test]
    fn a_package_missing_from_the_table_or_listed_with_another_version_is_reported() {
        let listed = [dependency("alpha", "0.9.0", "MIT")];
        let actual = [
            dependency("alpha", "1.0.0", "MIT"),
            dependency("zeta", "1.0.0", "MIT"),
        ];

        let violations = violations(&actual, &table(&listed));

        assert_eq!(
            violations,
            [
                "THIRD_PARTY_NOTICES.md 的依赖表缺少这一行：| `alpha` | 1.0.0 | MIT |",
                "THIRD_PARTY_NOTICES.md 的依赖表缺少这一行：| `zeta` | 1.0.0 | MIT |",
                "THIRD_PARTY_NOTICES.md 的依赖表多出这一行：| `alpha` | 0.9.0 | MIT |",
            ]
        );
    }

    #[test]
    fn a_package_under_a_license_that_is_not_allowed_is_reported_even_when_listed() {
        let dependencies = [dependency("omega", "3.0.0", "GPL-2.0-only")];

        let violations = violations(&dependencies, &table(&dependencies));

        assert_eq!(violations.len(), 1);
        assert!(violations[0].starts_with("omega 3.0.0：许可「GPL-2.0-only」不在允许之列"));
    }
}
