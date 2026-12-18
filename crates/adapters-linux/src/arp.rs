use std::collections::VecDeque;
use std::convert::Infallible;
use std::fs;
use std::net::Ipv4Addr;
use std::path::PathBuf;

use box_ports::Port;
use box_types::neighbour::{Neighbours, Notice, Request};
use box_types::Supply;

/// 标志中表示硬件地址已解析出的一位。
const COMPLETE: u32 = 0x2;

/// 邻居的端口：每次被询问时读取邻居表，列出其中硬件地址已解析出的各项的地址。
///
/// 邻居表是一份文件，格式与内核给出的 `/proc/net/arp` 相同。没有给出文件，或文件无法读取时，
/// 列出的是空表。
pub struct Arp {
    table: Option<PathBuf>,
    notices: VecDeque<Notice>,
}

impl Arp {
    /// 读取 `table` 处的邻居表；为 `None` 时不读取任何文件。
    pub fn new(table: Option<PathBuf>) -> Self {
        Arp {
            table,
            notices: VecDeque::new(),
        }
    }
}

/// 表中硬件地址已解析出的各项的地址。
///
/// 第一行是表头；此后每行一项，各栏以空白分隔，依次是地址、硬件类型、标志、硬件地址、掩码、接口。
/// 不合乎该格式的行略过。
fn complete(table: &str) -> Vec<Ipv4Addr> {
    let entry = |line: &str| {
        let mut columns = line.split_whitespace();
        let address = columns.next()?.parse().ok()?;
        let flags = columns.nth(1)?.strip_prefix("0x")?;
        let flags = u32::from_str_radix(flags, 16).ok()?;
        (flags & COMPLETE != 0).then_some(address)
    };
    table.lines().skip(1).filter_map(entry).collect()
}

impl Port<Neighbours> for Arp {
    fn request(&mut self, request: Request) {
        match request {
            Request::List => {
                let read = |table: &PathBuf| fs::read_to_string(table).ok();
                let table = self.table.as_ref().and_then(read).unwrap_or_default();
                self.notices.push_back(Notice::Listed(complete(&table)));
            }
        }
    }

    fn poll(&mut self) -> Option<Notice> {
        self.notices.pop_front()
    }

    fn pull(&mut self, _supply: &mut dyn Supply<Infallible>) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str =
        "IP address       HW type     Flags       HW address            Mask     Device\n";
    /// 没有任何一项。
    const NONE: [Ipv4Addr; 0] = [];

    /// 在临时目录中写出一份表，返回它的路径。
    fn written(name: &str, rows: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("castlink-arp-{}-{name}", std::process::id()));
        fs::write(&path, format!("{HEADER}{rows}")).expect("临时目录可写");
        path
    }

    fn listed(arp: &mut Arp) -> Vec<Ipv4Addr> {
        arp.request(Request::List);
        let Some(Notice::Listed(listed)) = arp.poll() else {
            panic!("被询问之后应当列出一次");
        };
        assert_eq!(arp.poll(), None, "只列出一次");
        listed
    }

    #[test]
    fn it_lists_the_entries_whose_hardware_address_is_known() {
        let rows = "\
192.168.4.2      0x1         0x2         aa:bb:cc:00:00:02     *        wlan0
192.168.4.3      0x1         0x0         00:00:00:00:00:00     *        wlan0
192.168.4.4      0x1         0x6         aa:bb:cc:00:00:04     *        wlan0
192.168.4.5      0x1         0xa         aa:bb:cc:00:00:05     *        wlan0
192.168.4.6      0x1         0xc         aa:bb:cc:00:00:06     *        wlan0
";
        let path = written("known", rows);
        let mut arp = Arp::new(Some(path.clone()));

        // 标志是十六进制数，其中的一位表示硬件地址已解析出。
        let known = [2, 4, 5].map(|host| Ipv4Addr::new(192, 168, 4, host));
        assert_eq!(listed(&mut arp), known);

        // 表有变化时，下一次列出的是新的内容。
        fs::write(&path, HEADER).expect("临时目录可写");
        assert_eq!(listed(&mut arp), NONE);
        fs::remove_file(path).expect("可以删除");
    }

    #[test]
    fn rows_that_are_not_entries_are_passed_over() {
        let rows = "\
not-an-address   0x1         0x2         aa:bb:cc:00:00:02     *        wlan0
192.168.4.5      0x1
192.168.4.6      0x1         2           aa:bb:cc:00:00:06     *        wlan0
192.168.4.7      0x1         0xZZ        aa:bb:cc:00:00:07     *        wlan0

192.168.4.8      0x1         0x2         aa:bb:cc:00:00:08     *        wlan0
";
        let path = written("odd", rows);
        let mut arp = Arp::new(Some(path.clone()));

        assert_eq!(listed(&mut arp), [Ipv4Addr::new(192, 168, 4, 8)]);
        fs::remove_file(path).expect("可以删除");
    }

    #[test]
    fn the_header_is_never_read_as_an_entry() {
        // 表头的位置上即使是一项合乎格式的内容，也不列出。
        let path = std::env::temp_dir().join(format!("castlink-arp-{}-head", std::process::id()));
        fs::write(&path, "192.168.4.2 0x1 0x2 aa:bb:cc:00:00:02 * wlan0\n").expect("临时目录可写");

        assert_eq!(listed(&mut Arp::new(Some(path.clone()))), NONE);
        fs::remove_file(path).expect("可以删除");
    }

    #[test]
    fn a_table_that_cannot_be_read_or_was_not_given_lists_nothing_and_nothing_is_sent() {
        let mut arp = Arp::new(Some(PathBuf::from("/nonexistent/castlink/arp")));
        assert_eq!(listed(&mut arp), NONE);
        assert_eq!(listed(&mut Arp::new(None)), NONE);

        let mut never = |lane: Infallible, _: usize, _: &mut box_types::Segments| match lane {};
        assert!(!arp.pull(&mut never));
    }
}
