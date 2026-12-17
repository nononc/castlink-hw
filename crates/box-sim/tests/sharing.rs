//! 一个节点上并排运行几个状态机，共用该节点的网络：各自的端口、连接与连接请求互不相干。

mod support;

use std::collections::VecDeque;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;

use box_sim::{Census, Node, Sim};
use box_types::datagram::{self, Datagrams};
use box_types::stream::{self, ConnId, ConnectRequest, Streams};
use box_types::{
    Beside, Boundary, Control, Either, Input, InputOf, Instant, Machine, NoticeOf, Output,
    OutputOf, RequestOf,
};
use bytes::Bytes;
use support::{pattern, Client, ClientCommand, ClientEvent, Echo, EchoEvent, PORT};

/// 把收到的命令原样作为要求向下提出，把下层的报告原样上报。
struct Bare<B: Boundary> {
    outputs: VecDeque<OutputOf<Self>>,
}

impl<B: Boundary> Bare<B> {
    fn new() -> Self {
        Bare {
            outputs: VecDeque::new(),
        }
    }
}

impl<B: Boundary> Machine for Bare<B> {
    type Down = B;
    type Up = Control<RequestOf<B>, NoticeOf<B>>;
    type Job = Infallible;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(request) => self.outputs.push_back(Output::Below(request)),
            Input::Below(notice) => self.outputs.push_back(Output::Above(notice)),
            Input::Tick => {}
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}

/// 并排的两个部分，各自直接使用字节流。
type Two = Beside<Bare<Streams>, Bare<Streams>>;

const OTHER: u16 = PORT + 1;
const UNUSED: u16 = PORT + 9;

fn two(sim: &mut Sim) -> Node<Two> {
    sim.add_node("shared", Beside::new(Bare::new(), Bare::new()))
}

fn left<A, B>(request: A) -> Either<A, B> {
    Either::Left(request)
}

fn right<A, B>(request: B) -> Either<A, B> {
    Either::Right(request)
}

fn listen(port: u16) -> stream::Request {
    stream::Request::Listen { port }
}

fn connect(to: SocketAddr) -> stream::Request {
    stream::Request::Connect {
        request: ConnectRequest(1),
        to,
    }
}

fn settle(sim: &mut Sim) {
    assert!(sim.run_until_quiet(Duration::from_secs(5)));
}

/// 两个节点互为对方的服务端：每个节点上并排运行一个回显服务端和一个客户端，由 `side_by_side` 决定左右。
fn exchanged<M>(
    side_by_side: impl Fn(Echo, Client) -> M,
    start: impl Fn(ClientCommand) -> box_sim::CommandOf<M>,
    split: impl Fn(box_sim::EventOf<M>) -> Either<EchoEvent, ClientEvent>,
) where
    M: box_sim::Hostable,
{
    let mut sim = Sim::new(4);
    // 地址在节点加入之前即可确定：按加入的先后分配。
    let first_address = SocketAddr::new(Sim::nth_address(0), PORT);
    let second_address = SocketAddr::new(Sim::nth_address(1), PORT);
    assert_ne!(first_address, second_address);
    let node = |sim: &mut Sim, name, peer, payload| {
        let client = Client::new(peer, pattern(payload));
        sim.add_node(name, side_by_side(Echo::new(PORT), client))
    };
    let first = node(&mut sim, "first", second_address, 30_000);
    let second = node(&mut sim, "second", first_address, 12_000);
    assert_eq!(sim.address(first.id()), first_address.ip());
    assert_eq!(sim.address(second.id()), second_address.ip());

    sim.command(first, start(ClientCommand::Start));
    sim.command(second, start(ClientCommand::Start));
    assert!(sim.run_until_quiet(Duration::from_secs(60)));

    for node in [first, second] {
        let (mut echo, mut client) = (Vec::new(), Vec::new());
        for event in sim.take_events(node) {
            match split(event) {
                Either::Left(event) => echo.push(event),
                Either::Right(event) => client.push(event),
            }
        }
        assert_eq!(
            client,
            [
                ClientEvent::Connected,
                ClientEvent::Completed { intact: true }
            ]
        );
        assert_eq!(echo.len(), 2);
        assert!(matches!(echo[0], EchoEvent::Opened(ConnId(_))));
        assert!(matches!(echo[1], EchoEvent::PeerClosed(ConnId(_))));
    }
    assert_eq!(
        sim.census(),
        Census {
            listeners: 2,
            ..Census::default()
        }
    );
}

#[test]
fn two_machines_on_one_node_each_carry_on_their_own_exchange() {
    exchanged(Beside::new, Either::Right, |event| event);
}

#[test]
fn which_of_the_two_machines_stands_on_the_left_makes_no_difference() {
    exchanged(
        |echo, client| Beside::new(client, echo),
        Either::Left,
        |event| match event {
            Either::Left(event) => Either::Right(event),
            Either::Right(event) => Either::Left(event),
        },
    );
}

#[test]
fn an_inbound_connection_goes_to_the_part_listening_on_its_port() {
    let mut sim = Sim::new(5);
    let shared = two(&mut sim);
    let caller = sim.add_node("caller", Bare::<Streams>::new());
    let at = |port| SocketAddr::new(Sim::nth_address(0), port);
    sim.command(shared, left(listen(PORT)));
    sim.command(shared, right(listen(OTHER)));

    sim.command(caller, connect(at(OTHER)));
    settle(&mut sim);
    sim.command(caller, connect(at(PORT)));
    settle(&mut sim);

    let from = SocketAddr::new(Sim::nth_address(1), 0);
    let accepted = |port, conn| stream::Notice::Accepted {
        port,
        conn: ConnId(conn),
        from,
    };
    assert_eq!(
        sim.take_events(shared),
        [right(accepted(OTHER, 0)), left(accepted(PORT, 1))]
    );
}

#[test]
fn two_parts_may_use_the_same_request_number_and_each_gets_its_own_result() {
    let mut sim = Sim::new(6);
    let shared = two(&mut sim);
    let callee = sim.add_node("callee", Bare::<Streams>::new());
    let at = |port| SocketAddr::new(Sim::nth_address(1), port);
    sim.command(callee, listen(PORT));

    sim.command(shared, left(connect(at(UNUSED))));
    sim.command(shared, right(connect(at(PORT))));
    settle(&mut sim);

    let request = ConnectRequest(1);
    assert_eq!(
        sim.take_events(shared),
        [
            left(stream::Notice::ConnectFailed { request }),
            right(stream::Notice::Connected {
                request,
                conn: ConnId(0)
            }),
        ]
    );
}

/// 右边的部分经端口 [`OTHER`] 接受了一条来自 `caller` 的连接。
fn with_a_connection_on_the_right() -> (Sim, Node<Two>, Node<Bare<Streams>>) {
    let mut sim = Sim::new(7);
    let shared = two(&mut sim);
    let caller = sim.add_node("caller", Bare::<Streams>::new());
    sim.command(shared, right(listen(OTHER)));
    sim.command(caller, connect(SocketAddr::new(Sim::nth_address(0), OTHER)));
    settle(&mut sim);
    assert_eq!(sim.take_events(shared).len(), 1);
    (sim, shared, caller)
}

#[test]
fn the_closing_of_a_connection_is_reported_to_the_part_that_holds_it() {
    let (mut sim, shared, caller) = with_a_connection_on_the_right();
    let closed = right(stream::Notice::Closed { conn: ConnId(0) });

    sim.command(caller, stream::Request::Close { conn: ConnId(0) });
    settle(&mut sim);

    assert_eq!(sim.take_events(shared), [closed]);
}

#[test]
fn a_reset_connection_is_reported_to_the_part_that_holds_it() {
    let (mut sim, shared, _) = with_a_connection_on_the_right();
    let closed = right(stream::Notice::Closed { conn: ConnId(0) });

    let link = sim.links()[0].id;
    sim.reset_link(link);

    assert_eq!(sim.take_events(shared), [closed]);
}

#[test]
#[should_panic(expected = "节点「shared」关闭不存在的连接 0")]
fn a_part_cannot_close_a_connection_held_by_another_part() {
    let (mut sim, shared, _) = with_a_connection_on_the_right();

    sim.command(shared, left(stream::Request::Close { conn: ConnId(0) }));
}

#[test]
#[should_panic(expected = "节点「shared」重复监听端口 7001")]
fn two_parts_cannot_listen_on_the_same_port() {
    let (mut sim, shared, _) = with_a_connection_on_the_right();

    sim.command(shared, left(listen(OTHER)));
}

#[test]
#[should_panic(expected = "节点「shared」停止监听未在监听的端口 7001")]
fn a_part_cannot_stop_another_part_listening() {
    let (mut sim, shared, _) = with_a_connection_on_the_right();

    sim.command(shared, left(stream::Request::Unlisten { port: OTHER }));
}

#[test]
fn a_part_that_stops_listening_frees_the_port_for_the_other_part() {
    let (mut sim, shared, caller) = with_a_connection_on_the_right();
    sim.command(shared, right(stream::Request::Unlisten { port: OTHER }));
    sim.command(shared, left(listen(OTHER)));

    sim.command(caller, connect(SocketAddr::new(Sim::nth_address(0), OTHER)));
    settle(&mut sim);

    let accepted = stream::Notice::Accepted {
        port: OTHER,
        conn: ConnId(1),
        from: SocketAddr::new(Sim::nth_address(1), 0),
    };
    assert_eq!(sim.take_events(shared), [left(accepted)]);
}

/// 并排的两个部分，各自直接使用数据报。
type Posts = Beside<Bare<Datagrams>, Bare<Datagrams>>;

const HERE: u16 = 5000;
const THERE: u16 = 5001;

/// 左边的部分绑定了端口 [`HERE`]，右边的部分绑定了端口 [`THERE`]。
fn posts() -> (Sim, Node<Posts>) {
    let mut sim = Sim::new(8);
    let shared = sim.add_node("shared", Beside::new(Bare::new(), Bare::new()));
    sim.command(shared, left(datagram::Request::Bind { port: HERE }));
    sim.command(shared, right(datagram::Request::Bind { port: THERE }));
    (sim, shared)
}

fn send(port: u16, to: SocketAddr) -> datagram::Request {
    datagram::Request::Send {
        port,
        to,
        payload: Bytes::from_static(b"hi"),
    }
}

#[test]
fn a_datagram_goes_to_the_part_bound_to_its_port() {
    let (mut sim, shared) = posts();
    let sender = sim.add_node("sender", Bare::<Datagrams>::new());
    let at = |port| SocketAddr::new(Sim::nth_address(0), port);
    sim.command(sender, datagram::Request::Bind { port: HERE });

    sim.command(sender, send(HERE, at(THERE)));
    settle(&mut sim);
    sim.command(sender, send(HERE, at(HERE)));
    settle(&mut sim);

    let ports: Vec<Either<u16, u16>> = sim
        .take_events(shared)
        .into_iter()
        .map(|event| match event {
            Either::Left(datagram::Notice::Received { port, .. }) => Either::Left(port),
            Either::Right(datagram::Notice::Received { port, .. }) => Either::Right(port),
        })
        .collect();
    assert_eq!(ports, [right(THERE), left(HERE)]);
}

#[test]
#[should_panic(expected = "节点「shared」从未绑定的端口 5001 发出数据报")]
fn a_part_cannot_send_from_a_port_bound_by_another_part() {
    let (mut sim, shared) = posts();
    let to = SocketAddr::new(Sim::nth_address(0), HERE);

    sim.command(shared, left(send(THERE, to)));
}

/// 各个部分先后收到的数据报所在的端口。
fn received(sim: &mut Sim, shared: Node<Posts>) -> Vec<Either<u16, u16>> {
    let port = |event| match event {
        Either::Left(datagram::Notice::Received { port, .. }) => Either::Left(port),
        Either::Right(datagram::Notice::Received { port, .. }) => Either::Right(port),
    };
    sim.take_events(shared).into_iter().map(port).collect()
}

#[test]
fn a_datagram_reaches_every_part_bound_to_its_port_and_each_sends_only_from_its_own() {
    let (mut sim, shared) = posts();
    // 左边的部分同样绑定右边已绑定的端口。
    sim.command(shared, left(datagram::Request::Bind { port: THERE }));
    assert_eq!(sim.census().bound, 3);
    let sender = sim.add_node("sender", Bare::<Datagrams>::new());
    sim.command(sender, datagram::Request::Bind { port: HERE });

    sim.command(
        sender,
        send(HERE, SocketAddr::new(Sim::nth_address(0), THERE)),
    );
    settle(&mut sim);

    // 两个部分各得一份，自左至右。
    let got = sim.take_events(shared);
    let payload = |event: &Either<datagram::Notice, datagram::Notice>| match event {
        Either::Left(datagram::Notice::Received { payload, .. })
        | Either::Right(datagram::Notice::Received { payload, .. }) => payload.clone(),
    };
    assert_eq!(got.iter().map(payload).collect::<Vec<_>>(), ["hi", "hi"]);
    assert!(matches!(
        got.as_slice(),
        [Either::Left(_), Either::Right(_)]
    ));

    // 两个部分均可从该端口发出。
    let to = SocketAddr::new(Sim::nth_address(0), HERE);
    sim.command(shared, left(send(THERE, to)));
    sim.command(shared, right(send(THERE, to)));
    settle(&mut sim);
    assert_eq!(received(&mut sim, shared), [left(HERE), left(HERE)]);
}

#[test]
fn a_part_that_unbinds_a_shared_port_leaves_it_to_the_other() {
    let (mut sim, shared) = posts();
    sim.command(shared, left(datagram::Request::Bind { port: THERE }));
    sim.command(shared, right(datagram::Request::Unbind { port: THERE }));
    assert_eq!(sim.census().bound, 2);

    sim.command(
        shared,
        left(send(HERE, SocketAddr::new(Sim::nth_address(0), THERE))),
    );
    settle(&mut sim);

    assert_eq!(received(&mut sim, shared), [left(THERE)]);
}

#[test]
#[should_panic(expected = "节点「shared」从未绑定的端口 5001 发出数据报")]
fn a_part_that_has_unbound_a_shared_port_no_longer_sends_from_it() {
    let (mut sim, shared) = posts();
    sim.command(shared, left(datagram::Request::Bind { port: THERE }));
    sim.command(shared, left(datagram::Request::Unbind { port: THERE }));

    sim.command(
        shared,
        left(send(THERE, SocketAddr::new(Sim::nth_address(0), HERE))),
    );
}

#[test]
fn a_group_is_joined_by_the_port_and_left_when_no_part_is_bound_to_it_any_more() {
    let (mut sim, shared) = posts();
    let group: std::net::IpAddr = "224.0.0.251".parse().expect("是地址");
    let to_group = SocketAddr::new(group, THERE);
    let join = datagram::Request::Join { port: THERE, group };
    // 右边的部分在该端口上加入多播组；左边的部分只绑定该端口。
    sim.command(shared, right(join));
    sim.command(shared, left(datagram::Request::Bind { port: THERE }));

    sim.command(shared, left(send(HERE, to_group)));
    settle(&mut sim);
    assert_eq!(received(&mut sim, shared), [left(THERE), right(THERE)]);

    // 加入的一方解除绑定：仍有部分绑定该端口，多播组并未退出。
    sim.command(shared, right(datagram::Request::Unbind { port: THERE }));
    sim.command(shared, left(send(HERE, to_group)));
    settle(&mut sim);
    assert_eq!(received(&mut sim, shared), [left(THERE)]);

    // 最后一个部分解除绑定之后多播组随之退出：重新绑定而不加入时不再收到。
    sim.command(shared, left(datagram::Request::Unbind { port: THERE }));
    sim.command(shared, left(datagram::Request::Bind { port: THERE }));
    sim.command(shared, left(send(HERE, to_group)));
    settle(&mut sim);
    assert_eq!(received(&mut sim, shared), []);
}

#[test]
#[should_panic(expected = "节点「shared」解除未绑定的端口 5001")]
fn a_part_cannot_unbind_a_port_bound_by_another_part() {
    let (mut sim, shared) = posts();

    sim.command(shared, left(datagram::Request::Unbind { port: THERE }));
}

#[test]
fn a_part_that_unbinds_a_port_frees_it_for_the_other_part() {
    let (mut sim, shared) = posts();
    sim.command(shared, right(datagram::Request::Unbind { port: THERE }));
    sim.command(shared, left(datagram::Request::Bind { port: THERE }));

    sim.command(
        shared,
        left(send(HERE, SocketAddr::new(Sim::nth_address(0), THERE))),
    );
    settle(&mut sim);

    let got = sim.take_events(shared);
    assert!(
        matches!(
            got.as_slice(),
            [Either::Left(datagram::Notice::Received { port: THERE, .. })]
        ),
        "{got:?}"
    );
}
