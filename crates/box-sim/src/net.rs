//! 仿真能够提供给状态机的下方边界。

use box_types::datagram::Datagrams;
use box_types::stream::{ConnId, Streams};
use box_types::{Both, Boundary, Either, Nothing, NoticeOf, RequestOf};

/// 仿真提供的全部边界：字节流与数据报的合并。
pub type Full = Both<Streams, Datagrams>;

/// 仿真能够提供的下方边界：字节流、数据报、不存在的边界（[`Nothing`]），以及它们的任意合并。
///
/// 合并而成的边界中，每一道不再由合并构成的边界是一个部分，自左至右从 0 起编号。状态机由几个状态机并排
/// 构成时，它的下方边界即为这种形式。各个部分共用节点的地址，各自监听、连接、绑定端口、收发，
/// 与一个进程内的几个部分共用操作系统的网络相同：
///
/// - 入站连接交给监听该端口的部分，一个端口只能由一个部分监听。到达的数据报交给绑定该端口的各个部分，
///   各得一份。
/// - 各个部分自行选取的连接请求编号可以相同，结果交给提出请求的部分。
/// - 每条连接只属于建立它的部分。一个部分监听的端口与它的连接，对其余部分而言不存在。
pub trait Network: Boundary {
    /// 该边界中部分的数量。
    const PARTS: usize;

    /// 一项要求出自哪一个部分，以及它在 [`Full`] 上的形式。
    fn widen(request: Self::Request) -> (usize, RequestOf<Full>);

    /// [`Full`] 上的一项报告交给第 `part` 个部分时在该边界上的形式。该部分没有相应的报告时为 `None`。
    fn narrow(part: usize, notice: NoticeOf<Full>) -> Option<Self::Notice>;

    /// 第 `part` 个部分的一条连接在该边界上对应的通道。该部分不是字节流时为 `None`。
    fn lane(part: usize, conn: ConnId) -> Option<Self::Lane>;
}

impl Network for Streams {
    const PARTS: usize = 1;

    fn widen(request: Self::Request) -> (usize, RequestOf<Full>) {
        (0, Either::Left(request))
    }

    fn narrow(_part: usize, notice: NoticeOf<Full>) -> Option<Self::Notice> {
        match notice {
            Either::Left(notice) => Some(notice),
            Either::Right(_) => None,
        }
    }

    fn lane(_part: usize, conn: ConnId) -> Option<ConnId> {
        Some(conn)
    }
}

impl Network for Datagrams {
    const PARTS: usize = 1;

    fn widen(request: Self::Request) -> (usize, RequestOf<Full>) {
        (0, Either::Right(request))
    }

    fn narrow(_part: usize, notice: NoticeOf<Full>) -> Option<Self::Notice> {
        match notice {
            Either::Right(notice) => Some(notice),
            Either::Left(_) => None,
        }
    }

    fn lane(_part: usize, _conn: ConnId) -> Option<Self::Lane> {
        None
    }
}

impl Network for Nothing {
    const PARTS: usize = 1;

    fn widen(request: Self::Request) -> (usize, RequestOf<Full>) {
        match request {}
    }

    fn narrow(_part: usize, _notice: NoticeOf<Full>) -> Option<Self::Notice> {
        None
    }

    fn lane(_part: usize, _conn: ConnId) -> Option<Self::Lane> {
        None
    }
}

impl<A: Network, B: Network> Network for Both<A, B> {
    const PARTS: usize = A::PARTS + B::PARTS;

    fn widen(request: Self::Request) -> (usize, RequestOf<Full>) {
        match request {
            Either::Left(request) => A::widen(request),
            Either::Right(request) => {
                let (part, request) = B::widen(request);
                (A::PARTS + part, request)
            }
        }
    }

    fn narrow(part: usize, notice: NoticeOf<Full>) -> Option<Self::Notice> {
        match part.checked_sub(A::PARTS) {
            None => A::narrow(part, notice).map(Either::Left),
            Some(part) => B::narrow(part, notice).map(Either::Right),
        }
    }

    fn lane(part: usize, conn: ConnId) -> Option<Self::Lane> {
        match part.checked_sub(A::PARTS) {
            None => A::lane(part, conn).map(Either::Left),
            Some(part) => B::lane(part, conn).map(Either::Right),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};

    use box_types::{datagram, stream};
    use bytes::BytesMut;

    use super::*;

    /// 四个部分：字节流、不存在的边界、数据报、字节流。
    type Mixed = Both<Both<Streams, Nothing>, Both<Datagrams, Streams>>;

    fn listen(port: u16) -> stream::Request {
        stream::Request::Listen { port }
    }

    fn bind(port: u16) -> datagram::Request {
        datagram::Request::Bind { port }
    }

    fn closed(conn: u32) -> NoticeOf<Full> {
        Either::Left(stream::Notice::Closed { conn: ConnId(conn) })
    }

    fn received(port: u16) -> NoticeOf<Full> {
        Either::Right(datagram::Notice::Received {
            port,
            from: SocketAddr::new(Ipv4Addr::new(192, 0, 2, 9).into(), 5000),
            payload: BytesMut::from(&b"hi"[..]),
        })
    }

    #[test]
    fn the_parts_of_a_combined_boundary_are_counted_from_the_left() {
        assert_eq!(Streams::PARTS, 1);
        assert_eq!(Full::PARTS, 2);
        assert_eq!(Mixed::PARTS, 4);
    }

    #[test]
    fn a_request_is_marked_with_the_part_it_comes_from() {
        assert_eq!(
            Mixed::widen(Either::Left(Either::Left(listen(7000)))),
            (0, Either::Left(listen(7000)))
        );
        assert_eq!(
            Mixed::widen(Either::Right(Either::Left(bind(5000)))),
            (2, Either::Right(bind(5000)))
        );
        assert_eq!(
            Mixed::widen(Either::Right(Either::Right(listen(8000)))),
            (3, Either::Left(listen(8000)))
        );
    }

    #[test]
    fn a_notice_takes_the_form_it_has_for_the_part_it_is_meant_for() {
        let closed_for = |part| Mixed::narrow(part, closed(4));
        let closing = stream::Notice::Closed { conn: ConnId(4) };

        assert_eq!(
            closed_for(0),
            Some(Either::Left(Either::Left(closing.clone())))
        );
        assert_eq!(closed_for(3), Some(Either::Right(Either::Right(closing))));
        assert_eq!(closed_for(1), None);
        assert_eq!(closed_for(2), None);

        let Some(Either::Right(Either::Left(datagram::Notice::Received { port, .. }))) =
            Mixed::narrow(2, received(5000))
        else {
            panic!("数据报应当交给第 2 个部分");
        };
        assert_eq!(port, 5000);
        assert_eq!(Mixed::narrow(0, received(5000)), None);
        assert_eq!(Mixed::narrow(3, received(5000)), None);
    }

    #[test]
    fn a_connection_is_a_lane_of_the_part_that_holds_it() {
        let conn = ConnId(6);

        assert_eq!(Mixed::lane(0, conn), Some(Either::Left(Either::Left(conn))));
        assert_eq!(
            Mixed::lane(3, conn),
            Some(Either::Right(Either::Right(conn)))
        );
        assert_eq!(Mixed::lane(1, conn), None);
        assert_eq!(Mixed::lane(2, conn), None);
        assert_eq!(Full::lane(0, conn), Some(Either::Left(conn)));
        assert_eq!(Full::lane(1, conn), None);
    }
}
