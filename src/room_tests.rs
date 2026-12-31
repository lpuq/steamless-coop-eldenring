//! Real Iroh connections on loopback, with stand-ins for the game's sockets.
use super::*;
use crate::codes::generate;
use iroh::RelayMode;
use iroh::address_lookup::memory::MemoryLookup;
use std::net::UdpSocket as StdUdp;

struct Player {
    room: Arc<Room>,
    log: Arc<Mutex<Vec<Event>>>,
}

fn free_ports() -> [u16; 3] {
    let held: Vec<_> = (0..3).map(|_| std::net::TcpListener::bind("127.0.0.1:0").unwrap()).collect();
    [0, 1, 2].map(|i: usize| held[i].local_addr().unwrap().port())
}

async fn player(net: &MemoryLookup, me: &Keys, friend: Option<&Keys>, info: GameInfo) -> Player {
    let ep = builder(me).unwrap()
        .clear_address_lookup()
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0").unwrap()
        .address_lookup(net.clone())
        .bind().await.unwrap();
    net.set_endpoint_info(ep.addr());
    let log = Arc::new(Mutex::new(vec![]));
    let sink = log.clone();
    let room = Room::open(ep, me.clone(), friend.cloned(), info, move |e| sink.lock().unwrap().push(e));
    Player { room, log }
}

impl Player {
    async fn ready(&self) -> u8 {
        timeout(Duration::from_secs(20), self.room.ready()).await.expect("no slot").unwrap()
    }
    async fn linked(&self, count: usize) {
        for _ in 0..400 {
            if self.room.links.lock().unwrap().values().filter(|l| l.close_reason().is_none()).count() == count {
                return;
            }
            sleep(Duration::from_millis(50)).await;
        }
        panic!("expected {count} links, events: {:?}", self.log.lock().unwrap());
    }
    async fn game(&self) -> Game {
        let ports = free_ports();
        let local = Local::direct(self.room.slot().unwrap(), ports).await.unwrap();
        self.room.connect_game(local).unwrap();
        let own = ports[self.room.slot().unwrap() as usize];
        let udp = StdUdp::bind(("127.0.0.1", own)).unwrap();
        udp.set_nonblocking(true).unwrap();
        Game { udp: UdpSocket::from_std(udp).unwrap(), tcp: TcpListener::bind(("127.0.0.1", own)).await.unwrap(), ports }
    }
}

struct Game {
    udp: UdpSocket,
    tcp: TcpListener,
    ports: [u16; 3],
}

/// Datagrams can be lost, as on a real network, so repeat until one arrives.
async fn send(from: &Game, from_slot: u8, to: &Game, to_slot: u8, len: usize) {
    let data: Vec<u8> = (0..len).map(|i| (i as u8) ^ (from_slot * 16 + to_slot)).collect();
    let mut buf = vec![0; MAX_UDP];
    for _ in 0..80 {
        from.udp.send_to(&data, ("127.0.0.1", from.ports[to_slot as usize])).await.unwrap();
        while let Ok(Ok((n, addr))) = timeout(Duration::from_millis(150), to.udp.recv_from(&mut buf)).await {
            if buf[..n] == data {
                // The game must see the sender on that player's port.
                assert_eq!(addr.port(), to.ports[from_slot as usize]);
                return;
            }
        }
    }
    panic!("no datagram from {from_slot} to {to_slot}");
}

async fn stream(from: &Game, to: &Game, to_slot: u8) {
    let mut a = TcpStream::connect(("127.0.0.1", from.ports[to_slot as usize])).await.unwrap();
    let body = vec![7u8; 200_000];
    let (sent, mut got) = (body.clone(), vec![]);
    timeout(Duration::from_secs(10), async {
        let client = async {
            a.write_all(&sent).await.unwrap();
            a.shutdown().await.unwrap();
            let mut answer = String::new();
            a.read_to_string(&mut answer).await.unwrap();
            assert_eq!(answer, "done");
        };
        let server = async {
            let (mut b, _) = to.tcp.accept().await.unwrap();
            b.read_to_end(&mut got).await.unwrap();
            b.write_all(b"done").await.unwrap();
        };
        tokio::join!(client, server);
    })
    .await
    .expect("tcp stalled");
    assert_eq!(got, body);
}

fn keys() -> Keys {
    Keys::derive(&generate()).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn friend_drops_and_rejoins() {
    let net = MemoryLookup::new();
    let (h, g) = (keys(), keys());
    let host = player(&net, &h, None, GameInfo::default()).await;
    assert_eq!(host.ready().await, 0);
    let host_game = host.game().await;

    for round in 0..3 {
        let guest = player(&net, &g, Some(&h), GameInfo::default()).await;
        assert_eq!(guest.ready().await, 1, "round {round}");
        assert_eq!(guest.room.token(), host.room.token());
        let game = guest.game().await;
        host.linked(1).await;
        send(&game, 1, &host_game, 0, 200).await;
        send(&host_game, 0, &game, 1, 200).await;
        send(&host_game, 0, &game, 1, 9000).await;
        stream(&host_game, &game, 1).await;
        stream(&game, &host_game, 0).await;
        if round == 1 {
            // Crash: no goodbye reaches the host before the friend is back.
            std::mem::forget(guest);
        } else {
            guest.room.close().await;
            host.linked(0).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn host_restarts_while_guests_keep_playing() {
    let net = MemoryLookup::new();
    let (h, a, b) = (keys(), keys(), keys());
    let host = player(&net, &h, None, GameInfo::default()).await;
    let one = player(&net, &a, Some(&h), GameInfo::default()).await;
    assert_eq!(one.ready().await, 1);
    let two = player(&net, &b, Some(&h), GameInfo::default()).await;
    assert_eq!(two.ready().await, 2);
    let (g1, g2) = (one.game().await, two.game().await);
    host.room.close().await;
    drop(host);
    // The guests stay connected to each other meanwhile.
    send(&g1, 1, &g2, 2, 100).await;
    let host = player(&net, &h, None, GameInfo::default()).await;
    let g0 = host.game().await;
    host.linked(2).await;
    send(&g0, 0, &g1, 1, 100).await;
    send(&g0, 0, &g2, 2, 100).await;
    assert_eq!((one.room.slot(), two.room.slot()), (Some(1), Some(2)));
    assert!(one.log.lock().unwrap().contains(&Event::Reconnecting));
}

#[tokio::test(flavor = "multi_thread")]
async fn three_players_and_a_fourth() {
    let net = MemoryLookup::new();
    let k: Vec<_> = (0..4).map(|_| keys()).collect();
    let host = player(&net, &k[0], None, GameInfo::default()).await;
    let one = player(&net, &k[1], Some(&k[0]), GameInfo::default()).await;
    one.ready().await;
    let two = player(&net, &k[2], Some(&k[0]), GameInfo::default()).await;
    two.ready().await;
    for p in [&host, &one, &two] {
        p.linked(2).await;
    }
    let g = [host.game().await, one.game().await, two.game().await];
    for a in 0..3u8 {
        for b in (0..3u8).filter(|b| *b != a) {
            send(&g[a as usize], a, &g[b as usize], b, 300).await;
            stream(&g[a as usize], &g[b as usize], b).await;
        }
    }
    let four = player(&net, &k[3], Some(&k[0]), GameInfo::default()).await;
    assert!(timeout(Duration::from_secs(4), four.room.ready()).await.is_err());
    assert!(four.log.lock().unwrap().iter().any(|e| matches!(e, Event::Hint { .. })));
    four.room.close().await;

    // The first guest comes back and both others see them again.
    one.room.close().await;
    host.linked(1).await;
    drop(one);
    let one = player(&net, &k[1], Some(&k[0]), GameInfo::default()).await;
    assert_eq!(one.ready().await, 1);
    for p in [&host, &one, &two] {
        p.linked(2).await;
    }
    let g1 = one.game().await;
    send(&g[2], 2, &g1, 1, 300).await;
    send(&g1, 1, &g[2], 2, 300).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn both_entered_each_others_code() {
    for swap in [false, true] {
        let net = MemoryLookup::new();
        let (mut a, mut b) = (keys(), keys());
        if (a.secret.public() < b.secret.public()) == swap {
            std::mem::swap(&mut a, &mut b);
        }
        let first = player(&net, &a, Some(&b), GameInfo::default()).await;
        sleep(Duration::from_millis(300)).await;
        let second = player(&net, &b, Some(&a), GameInfo::default()).await;
        let (x, y) = tokio::join!(first.ready(), second.ready());
        assert_eq!((x.min(y), x.max(y)), (0, 1));
        assert_eq!(first.room.token(), second.room.token());
        first.linked(1).await;
        second.linked(1).await;
        let (ga, gb) = (first.game().await, second.game().await);
        send(&ga, x, &gb, y, 50).await;
        send(&gb, y, &ga, x, 50).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_secret_and_different_games() {
    let net = MemoryLookup::new();
    let (h, a, b) = (keys(), keys(), keys());
    let host = player(&net, &h, None, GameInfo { dlc: true, regulation: [1; 8] }).await;
    let fake = Keys { secret: h.secret.clone(), token: [0; 16] };
    let wrong = player(&net, &a, Some(&fake), GameInfo::default()).await;
    assert!(timeout(Duration::from_secs(20), wrong.room.ready()).await.unwrap().is_err());
    let guest = player(&net, &b, Some(&h), GameInfo { dlc: false, regulation: [1; 8] }).await;
    guest.ready().await;
    host.linked(1).await;
    let seen = |p: &Player, slot| p.log.lock().unwrap().contains(&Event::Mismatch { slot, dlc: true, game: false });
    assert!(seen(&host, 1) && seen(&guest, 0));
}

/// A friend on the public network, without a game. Prints what arrives from the host's game.
/// STEAMLESS_PEER_CODE=<host's code> cargo test public_friend -- --ignored --nocapture
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn public_friend() {
    let Ok(code) = std::env::var("STEAMLESS_PEER_CODE") else { return };
    let me = keys();
    let started = std::time::Instant::now();
    let ep = builder(&me).unwrap().bind().await.unwrap();
    let room = Room::open(ep, me, Some(Keys::derive(&code).unwrap()), GameInfo::default(),
        move |e| println!("{:>5.1}s {e:?}", started.elapsed().as_secs_f32()));
    let slot = timeout(Duration::from_secs(100), room.ready()).await.unwrap().unwrap();
    let ports = free_ports();
    room.connect_game(Local::direct(slot, ports).await.unwrap()).unwrap();
    let game = UdpSocket::bind(("127.0.0.1", ports[slot as usize])).await.unwrap();
    let mut buf = vec![0; MAX_UDP];
    for _ in 0..3 {
        let (len, from) = timeout(Duration::from_secs(100), game.recv_from(&mut buf)).await.unwrap().unwrap();
        println!("{len} bytes from the host's game on port index {:?}", ports.iter().position(|p| *p == from.port()));
    }
    room.close().await;
}
