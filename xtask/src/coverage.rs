//! 测试覆盖率：以编译器的插桩在本机运行工作区的全部用例，按 crate 汇总行覆盖率，并与下限比较。
//!
//! 计入的是各 crate `src/` 之下的源文件，其中包括供仿真使用的虚拟对端与器材。`tests/` 之下的用例、
//! 第三方依赖、标准库与本维护命令自身不计入。
//!
//! 过程分为三步，均在单独的构建目录（[`DIRECTORY`]）中进行，不影响通常的构建：
//!
//! 1. 以 `-C instrument-coverage` 编译并运行全部用例，每个用例进程写出一份计数。
//! 2. 用 `llvm-profdata` 合并各份计数。
//! 3. 用 `llvm-cov` 取得各源文件的汇总（或逐行的计数），按 crate 相加。

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// 每个 crate 的行覆盖率不得低于该百分比。
pub const FLOOR: u64 = 95;

/// 插桩的构建产物与计数所在的目录，相对于仓库的根目录。
pub const DIRECTORY: &str = "target/coverage";

/// 不计入的源文件：第三方依赖与标准库。
const IGNORED: &str = r"/\.cargo-home/|/rustc/";

/// 一组源文件中可执行的行数，以及其中至少执行过一次的行数。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub lines: u64,
    pub covered: u64,
}

impl Tally {
    /// 覆盖率是否不低于 `floor`（百分比）。没有可执行的行时视为达到。
    pub fn meets(self, floor: u64) -> bool {
        self.covered * 100 >= self.lines * floor
    }

    /// 覆盖率，写成带一位小数的百分比，向下取整：恰好达到下限之前不显示为达到。
    pub fn percent(self) -> String {
        if self.lines == 0 {
            return "100.0".to_owned();
        }
        let tenths = self.covered * 1000 / self.lines;
        format!("{}.{}", tenths / 10, tenths % 10)
    }

    fn add(&mut self, other: Tally) {
        self.lines += other.lines;
        self.covered += other.covered;
    }
}

/// 源文件属于哪个 crate：路径形如 `<root>/crates/<名称>/src/…` 时为该名称，否则不计入。
pub fn crate_of(file: &Path, root: &Path) -> Option<String> {
    let mut parts = file.strip_prefix(root).ok()?.components();
    let mut next = || Some(parts.next()?.as_os_str().to_str()?.to_owned());
    if next()? != "crates" {
        return None;
    }
    let name = next()?;
    (next()? == "src").then_some(name)
}

/// 由 `llvm-cov export --summary-only` 的输出，按 crate 汇总行覆盖率。
pub fn by_crate(export: &[u8], root: &Path) -> Result<BTreeMap<String, Tally>, String> {
    let malformed = || "llvm-cov 的输出不符合预期".to_owned();
    let export: serde_json::Value = serde_json::from_slice(export)
        .map_err(|error| format!("无法解析 llvm-cov 的输出：{error}"))?;
    let mut tallies: BTreeMap<String, Tally> = BTreeMap::new();
    let files = export["data"][0]["files"]
        .as_array()
        .ok_or_else(malformed)?;
    for file in files {
        let name = file["filename"].as_str().ok_or_else(malformed)?;
        let Some(owner) = crate_of(Path::new(name), root) else {
            continue;
        };
        let lines = &file["summary"]["lines"];
        let count = |key: &str| lines[key].as_u64().ok_or_else(malformed);
        tallies.entry(owner).or_default().add(Tally {
            lines: count("count")?,
            covered: count("covered")?,
        });
    }
    Ok(tallies)
}

/// 各 crate 的覆盖率，每行一个，最后是合计。
pub fn table(tallies: &BTreeMap<String, Tally>) -> String {
    let mut total = Tally::default();
    let mut text = String::new();
    let mut row = |name: &str, tally: Tally| {
        text.push_str(&format!(
            "{name:<20} {:>6} / {:<6} {:>6}%\n",
            tally.covered,
            tally.lines,
            tally.percent()
        ));
    };
    for (name, tally) in tallies {
        row(name, *tally);
        total.add(*tally);
    }
    row("合计", total);
    text
}

/// 覆盖率低于 `floor` 的各个 crate，各写成一句说明。
pub fn shortfalls(tallies: &BTreeMap<String, Tally>, floor: u64) -> Vec<String> {
    tallies
        .iter()
        .filter(|(_, tally)| !tally.meets(floor))
        .map(|(name, tally)| {
            format!(
                "{name}：行覆盖率 {}%，低于 {floor}%（{} 行未执行）",
                tally.percent(),
                tally.lines - tally.covered
            )
        })
        .collect()
}

/// `cargo test --no-run --message-format=json` 的输出中列出的各个可执行文件：各个用例，以及用例所运行的程序。
pub fn executables(messages: &[u8]) -> Vec<PathBuf> {
    String::from_utf8_lossy(messages)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|message| Some(PathBuf::from(message["executable"].as_str()?)))
        .collect()
}

/// `llvm-cov show` 的输出中，各 crate 的源文件里没有执行过的行：每个文件一项，行号自小到大。
pub fn unexecuted(show: &str, root: &Path) -> BTreeMap<PathBuf, Vec<u64>> {
    let mut missed: BTreeMap<PathBuf, Vec<u64>> = BTreeMap::new();
    let mut current: Option<PathBuf> = None;
    for line in show.lines() {
        // 每个源文件的一节以它的路径加冒号开头。
        if let Some(path) = line.strip_suffix(':').filter(|path| path.starts_with('/')) {
            let path = Path::new(path);
            current = crate_of(path, root)
                .and_then(|_| path.strip_prefix(root).ok())
                .map(Path::to_path_buf);
            continue;
        }
        // 源码的每一行形如「行号|次数|源码」；不可执行的行没有次数。
        let mut fields = line.splitn(3, '|');
        let (Some(number), Some(count), Some(_)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let (Some(file), Ok(number)) = (&current, number.trim().parse::<u64>()) else {
            continue;
        };
        if count.trim() == "0" {
            missed.entry(file.clone()).or_default().push(number);
        }
    }
    missed
}

/// 把自小到大的行号写成若干段，例如 `3-5, 9`。
pub fn ranges(lines: &[u64]) -> String {
    let mut spans: Vec<(u64, u64)> = Vec::new();
    for &line in lines {
        match spans.last_mut() {
            Some((_, last)) if *last + 1 == line => *last = line,
            _ => spans.push((line, line)),
        }
    }
    let written: Vec<String> = spans
        .into_iter()
        .map(|(first, last)| {
            if first == last {
                first.to_string()
            } else {
                format!("{first}-{last}")
            }
        })
        .collect();
    written.join(", ")
}

/// 一次度量的结果。
pub struct Measured {
    pub tallies: BTreeMap<String, Tally>,
    /// 各源文件中没有执行过的行。只在要求逐行列出时取得。
    pub unexecuted: BTreeMap<PathBuf, Vec<u64>>,
}

fn failed(what: &str, error: impl std::fmt::Display) -> String {
    format!("{what}：{error}")
}

/// 运行一条命令并取得它的标准输出；标准错误直接显示。命令失败时返回说明。
fn output(command: &mut Command, what: &str) -> Result<Vec<u8>, String> {
    let output = command
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| failed(&format!("无法运行 {what}"), error))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(failed(what, "以失败结束"))
    }
}

/// 编译器自带的 LLVM 工具所在的目录。
fn tools() -> Result<PathBuf, String> {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let text = |arguments: &[&str]| -> Result<String, String> {
        let stdout = output(Command::new(&rustc).args(arguments), "rustc")?;
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    };
    let sysroot = text(&["--print", "sysroot"])?;
    let version = text(&["--version", "--verbose"])?;
    let host = version
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .ok_or("rustc 没有给出宿主平台")?;
    Ok(Path::new(sysroot.trim())
        .join("lib/rustlib")
        .join(host)
        .join("bin"))
}

/// 以插桩运行工作区的全部用例并汇总。`listing` 为真时另取得各源文件中没有执行过的行。
pub fn measure(root: &Path, listing: bool) -> Result<Measured, String> {
    let directory = root.join(DIRECTORY);
    let profiles = directory.join("profiles");
    // 上一次留下的计数不得混入本次的结果。
    if profiles.exists() {
        fs::remove_dir_all(&profiles).map_err(|error| failed("无法清除上一次的计数", error))?;
    }
    fs::create_dir_all(&profiles).map_err(|error| failed("无法创建计数的目录", error))?;

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let test = |extra: &[&str]| {
        let mut command = Command::new(&cargo);
        command
            .args(["test", "--workspace", "--locked"])
            .args(extra)
            .env("CARGO_TARGET_DIR", &directory)
            .env("RUSTFLAGS", "-C instrument-coverage")
            .env("LLVM_PROFILE_FILE", profiles.join("%p-%m.profraw"));
        command
    };
    let built = output(
        &mut test(&["--no-run", "--message-format=json"]),
        "cargo test --no-run",
    )?;
    let executables = executables(&built);
    let (first, rest) = executables.split_first().ok_or("没有找到任何可执行文件")?;
    let ran = test(&[])
        .status()
        .map_err(|error| failed("无法运行 cargo test", error))?;
    if !ran.success() {
        return Err("用例未全部通过".to_owned());
    }

    let tools = tools()?;
    let merged = directory.join("merged.profdata");
    let counts: Vec<PathBuf> = fs::read_dir(&profiles)
        .map_err(|error| failed("无法读取计数的目录", error))?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .collect();
    output(
        Command::new(tools.join("llvm-profdata"))
            .args(["merge", "--sparse", "--output"])
            .arg(&merged)
            .args(&counts),
        "llvm-profdata",
    )?;

    let cov = |subcommand: &str, extra: &[&str]| {
        let mut profile = OsString::from("--instr-profile=");
        profile.push(&merged);
        let mut command = Command::new(tools.join("llvm-cov"));
        command
            .arg(subcommand)
            .args(extra)
            .arg(profile)
            .arg(format!("--ignore-filename-regex={IGNORED}"))
            .arg(first);
        for executable in rest {
            command.arg("--object").arg(executable);
        }
        command
    };
    let export = output(
        &mut cov("export", &["--format=text", "--summary-only"]),
        "llvm-cov export",
    )?;
    let unexecuted = if listing {
        let show = output(
            &mut cov("show", &["--show-instantiations=false"]),
            "llvm-cov show",
        )?;
        unexecuted(&String::from_utf8_lossy(&show), root)
    } else {
        BTreeMap::new()
    };
    Ok(Measured {
        tallies: by_crate(&export, root)?,
        unexecuted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tally(covered: u64, lines: u64) -> Tally {
        Tally { lines, covered }
    }

    #[test]
    fn a_source_file_belongs_to_the_crate_whose_src_directory_holds_it() {
        let root = Path::new("/work");
        let owner = |path: &str| crate_of(Path::new(path), root);

        assert_eq!(
            owner("/work/crates/box-model/src/audio.rs"),
            Some("box-model".to_owned())
        );
        assert_eq!(
            owner("/work/crates/proto-easyconn/src/ble/wire.rs"),
            Some("proto-easyconn".to_owned())
        );
        // 用例、本维护命令、第三方依赖与标准库不计入。
        assert_eq!(owner("/work/crates/box-model/tests/audio.rs"), None);
        assert_eq!(owner("/work/xtask/src/main.rs"), None);
        assert_eq!(
            owner("/work/.cargo-home/registry/src/x/bytes/src/lib.rs"),
            None
        );
        assert_eq!(owner("/rustc/abc/library/core/src/option.rs"), None);
        assert_eq!(owner("/work/crates/box-model"), None);
        assert_eq!(owner("/elsewhere/crates/box-model/src/audio.rs"), None);
    }

    #[test]
    fn the_floor_is_met_only_at_or_above_it_and_the_percentage_is_never_rounded_up() {
        assert!(tally(95, 100).meets(95));
        assert!(!tally(94, 100).meets(95));
        assert!(tally(100, 100).meets(95));
        assert!(!tally(9499, 10_000).meets(95));
        assert!(tally(9500, 10_000).meets(95));
        // 没有可执行的行。
        assert!(tally(0, 0).meets(95));

        assert_eq!(tally(95, 100).percent(), "95.0");
        assert_eq!(tally(9499, 10_000).percent(), "94.9");
        assert_eq!(tally(94_999, 100_000).percent(), "94.9");
        assert_eq!(tally(1, 3).percent(), "33.3");
        assert_eq!(tally(7, 7).percent(), "100.0");
        assert_eq!(tally(0, 0).percent(), "100.0");
    }

    const EXPORT: &str = r#"{"data":[{"files":[
        {"filename":"/work/crates/alpha/src/lib.rs","summary":{"lines":{"count":40,"covered":40,"percent":100}}},
        {"filename":"/work/crates/alpha/src/deep/part.rs","summary":{"lines":{"count":60,"covered":50,"percent":83}}},
        {"filename":"/work/crates/beta/src/lib.rs","summary":{"lines":{"count":10,"covered":10,"percent":100}}},
        {"filename":"/work/crates/beta/tests/all.rs","summary":{"lines":{"count":500,"covered":1,"percent":0}}},
        {"filename":"/work/xtask/src/main.rs","summary":{"lines":{"count":300,"covered":0,"percent":0}}}
    ],"totals":{}}],"type":"llvm.coverage.json.export","version":"2.0.1"}"#;

    #[test]
    fn the_summaries_of_the_files_are_added_up_by_crate() {
        let tallies = by_crate(EXPORT.as_bytes(), Path::new("/work")).expect("可以解析");

        assert_eq!(
            tallies.into_iter().collect::<Vec<_>>(),
            [
                ("alpha".to_owned(), tally(90, 100)),
                ("beta".to_owned(), tally(10, 10)),
            ]
        );
    }

    #[test]
    fn an_export_that_is_not_what_is_expected_is_refused() {
        let root = Path::new("/work");
        assert!(by_crate(b"not json", root).is_err());
        assert!(by_crate(br#"{"data":[]}"#, root).is_err());
        let no_count = r#"{"data":[{"files":[{"filename":"/work/crates/a/src/lib.rs","summary":{"lines":{"covered":1}}}]}]}"#;
        assert!(by_crate(no_count.as_bytes(), root).is_err());
        let no_name = r#"{"data":[{"files":[{"summary":{"lines":{"count":1,"covered":1}}}]}]}"#;
        assert!(by_crate(no_name.as_bytes(), root).is_err());
    }

    #[test]
    fn the_table_lists_each_crate_and_the_total_and_the_shortfalls_name_those_below_the_floor() {
        let tallies = by_crate(EXPORT.as_bytes(), Path::new("/work")).expect("可以解析");

        assert_eq!(
            table(&tallies),
            "alpha                    90 / 100      90.0%\n\
             beta                     10 / 10      100.0%\n\
             合计                      100 / 110      90.9%\n"
        );
        assert_eq!(
            shortfalls(&tallies, 95),
            ["alpha：行覆盖率 90.0%，低于 95%（10 行未执行）"]
        );
        assert_eq!(shortfalls(&tallies, 90), Vec::<String>::new());
    }

    #[test]
    fn the_executables_are_read_from_what_cargo_reports() {
        let messages = concat!(
            r#"{"reason":"compiler-artifact","profile":{"test":false},"executable":null,"filenames":["/t/libalpha.rlib"]}"#,
            "\n",
            r#"{"reason":"compiler-artifact","profile":{"test":true},"executable":"/t/deps/alpha-1a2b"}"#,
            "\n",
            "   Compiling alpha v0.1.0\n",
            r#"{"reason":"compiler-artifact","profile":{"test":false},"executable":"/t/debug/tool"}"#,
            "\n",
            r#"{"reason":"compiler-artifact","profile":{"test":true},"executable":"/t/deps/all-3c4d"}"#,
            "\n",
            r#"{"reason":"build-finished","success":true}"#,
            "\n",
        );

        assert_eq!(
            executables(messages.as_bytes()),
            [
                PathBuf::from("/t/deps/alpha-1a2b"),
                PathBuf::from("/t/debug/tool"),
                PathBuf::from("/t/deps/all-3c4d")
            ]
        );
        assert_eq!(executables(b""), Vec::<PathBuf>::new());
    }

    #[test]
    fn the_lines_never_executed_are_read_per_file_from_the_annotated_source() {
        let show = "\
/work/crates/alpha/src/lib.rs:
    1|       |//! 说明。
    2|      3|fn used() {
    3|      0|    never();
    4|      0|    never();
    5|  1.20k|}
    6|       |
    7|      0|fn unused() {}
  ------------------
  | 一段无关的说明
  ------------------

/work/crates/alpha/tests/all.rs:
    1|      0|fn in_a_test() {}

/work/.cargo-home/registry/src/x/bytes/src/lib.rs:
    9|      0|fn third_party() {}

/work/crates/beta/src/deep/part.rs:
   12|      0|let value = a | b;
   13|      1|done();
";

        let missed = unexecuted(show, Path::new("/work"));

        assert_eq!(
            missed.into_iter().collect::<Vec<_>>(),
            [
                (PathBuf::from("crates/alpha/src/lib.rs"), vec![3, 4, 7]),
                (PathBuf::from("crates/beta/src/deep/part.rs"), vec![12]),
            ]
        );
    }

    #[test]
    fn line_numbers_are_written_as_spans() {
        assert_eq!(ranges(&[]), "");
        assert_eq!(ranges(&[7]), "7");
        assert_eq!(ranges(&[3, 4, 5]), "3-5");
        assert_eq!(ranges(&[3, 4, 7, 9, 10]), "3-4, 7, 9-10");
    }
}
