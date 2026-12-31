//! Private room for up to three players over Iroh.
//!
//! Each PC has a fixed identity derived from its own code, and one of three local
//! game ports (its slot). The host has slot 0. Every pair of players shares one
//! encrypted connection that carries the game's local UDP and TCP traffic.
//!
//! Links may drop and return at any time while the games keep running. The host
//! remembers which slot belongs to whom, so a returning friend gets theirs back.
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use iroh::endpoint::{Connection, QuicTransportConfig, RecvStream, SendStream, presets};
use iroh::{Endpoint, EndpointId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{Semaphore, watch};
use tokio::time::{sleep, timeout};

use crate::codes::Keys;
use crate::events::Event;

pub const PORTS: [u16; 3] = [47584, 47585, 47586];
const ALPN: &[u8] = b"steamless-coop/3";
const MAX_UDP: usize = 65507;
const NO_SLOT: u8 = 0xff;
const INFO: usize = 9;

// Replies to a caller. Values below 3 are the caller's slot.
const WAIT: u8 = b'W'; // still finding out who hosts
const YOU_HOST: u8 = b'M'; // both entered each other's code, the caller hosts
const GUEST: u8 = b'G'; // this player joined somebody else
const FULL: u8 = b'F';
const REFUSED: u8 = b'X';

/// What has to match between players, sent along with every greeting.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct GameInfo {
    pub dlc: bool,
    pub regulation: [u8; 8],
}

impl GameInfo {
    fn encode(self) -> [u8; INFO] {
        let mut out = [self.dlc as u8; INFO];
        out[1..].copy_from_slice(&self.regulation);
        out
    }
    fn decode(raw: &[u8]) -> Self {
        Self { dlc: raw[0] == 1, regulation: raw[1..INFO].try_into().unwrap() }
    }
    fn compare(self, slot: u8, theirs: Self) -> Option<Event> {
        (self != theirs).then_some(Event::Mismatch {
            slot,
            dlc: self.dlc != theirs.dlc,
            game: self.regulation != theirs.regulation,
        })
    }
}

/// The game's side of the bridge. On Linux these sockets live in the game's private network.
pub struct Local {
    pub ports: [u16; 3],
    pub udp: Vec<(u8, UdpSocket)>,
    pub tcp: Vec<(u8, TcpListener)>,
    pub dial: Box<dyn Fn() -> std::io::Result<std::net::TcpStream> + Send + Sync>,
}

impl Local {
    /// Sockets on this computer's own loopback.
    pub async fn direct(slot: u8, ports: [u16; 3]) -> Result<Self> {
        let at = |p: u16| SocketAddr::from((Ipv4Addr::LOCALHOST, p));
        let busy = "Another program is using the co-op ports. Close other copies of the game and launcher.";
        // The game silently picks another port if its own is taken, so check first.
        drop(UdpSocket::bind(at(ports[slot as usize])).await.context(busy)?);
        drop(TcpListener::bind(at(ports[slot as usize])).await.context(busy)?);
        let (mut udp, mut tcp) = (vec![], vec![]);
        for peer in (0..3u8).filter(|p| *p != slot) {
            udp.push((peer, UdpSocket::bind(at(ports[peer as usize])).await.context(busy)?));
            tcp.push((peer, TcpListener::bind(at(ports[peer as usize])).await.context(busy)?));
        }
        let game = at(ports[slot as usize]);
        let dial = Box::new(move || std::net::TcpStream::connect_timeout(&game, Duration::from_secs(3)));
        Ok(Self { ports, udp, tcp, dial })
    }
}

struct Attached {
    udp: HashMap<u8, Arc<UdpSocket>>,
    game: SocketAddr,
    dial: Box<dyn Fn() -> std::io::Result<std::net::TcpStream> + Send + Sync>,
}

type Roster = Vec<(u8, EndpointId)>;

pub struct Room {
    ep: Endpoint,
    me: Keys,
    friend: Option<Keys>,
    info: GameInfo,
    /// None until it is clear who hosts. Never changes afterwards.
    slot: watch::Sender<Option<u8>>,
    links: Mutex<HashMap<u8, Connection>>,
    owners: Mutex<[Option<EndpointId>; 3]>,
    roster: watch::Sender<Roster>,
    local: OnceLock<Attached>,
    game_seen: AtomicBool,
    remote_seen: AtomicBool,
    large: Semaphore,
    fatal: watch::Sender<Option<String>>,
    emit: Box<dyn Fn(Event) + Send + Sync>,
}

pub fn builder(keys: &Keys) -> Result<iroh::endpoint::Builder> {
    let transport = QuicTransportConfig::builder()
        .keep_alive_interval(Duration::from_secs(4))
        .max_idle_timeout(Some(Duration::from_secs(16).try_into()?))
        .build();
    Ok(Endpoint::builder(presets::N0)
        .secret_key(keys.secret.clone())
        .alpns(vec![ALPN.to_vec()])
        .transport_config(transport))
}

impl Room {
    pub fn open(
        ep: Endpoint,
        me: Keys,
        friend: Option<Keys>,
        info: GameInfo,
        emit: impl Fn(Event) + Send + Sync + 'static,
    ) -> Arc<Self> {
        let hosting = friend.is_none();
        let room = Arc::new(Self {
            ep,
            me,
            friend,
            info,
            slot: watch::Sender::new(hosting.then_some(0)),
            links: Default::default(),
            owners: Default::default(),
            roster: watch::Sender::new(vec![]),
            local: OnceLock::new(),
            game_seen: AtomicBool::new(false),
            remote_seen: AtomicBool::new(false),
            large: Semaphore::new(24),
            fatal: watch::Sender::new(None),
            emit: Box::new(emit),
        });
        tokio::spawn(room.clone().accept_loop());
        if !hosting {
            tokio::spawn(room.clone().join_loop());
        }
        room
    }

    /// Waits until this PC has a slot. A guest gets it from the host.
    pub async fn ready(&self) -> Result<u8> {
        let mut slot = self.slot.subscribe();
        let mut fatal = self.fatal.subscribe();
        tokio::select! {
            s = slot.wait_for(|s| s.is_some()) => Ok(s?.unwrap()),
            f = fatal.wait_for(|f| f.is_some()) => bail!(f?.clone().unwrap()),
        }
    }

    pub fn slot(&self) -> Option<u8> {
        *self.slot.borrow()
    }

    /// The secret everyone in this room shares: the host's.
    pub fn token(&self) -> [u8; 16] {
        match (self.slot(), &self.friend) {
            (Some(0), _) | (_, None) => self.me.token,
            (_, Some(friend)) => friend.token,
        }
    }

    pub async fn close(&self) {
        for (_, link) in self.links.lock().unwrap().drain() {
            link.close(0u32.into(), b"left");
        }
        let _ = timeout(Duration::from_secs(4), self.ep.close()).await;
    }

    // ---- calls from other players -------------------------------------------------

    async fn accept_loop(self: Arc<Self>) {
        let pending = Arc::new(Semaphore::new(8));
        while let Some(incoming) = self.ep.accept().await {
            let Ok(permit) = pending.clone().try_acquire_owned() else {
                incoming.refuse();
                continue;
            };
            let room = self.clone();
            tokio::spawn(async move {
                // Strangers and stray packets end here. Nothing to tell the player.
                let _ = timeout(Duration::from_secs(20), async {
                    let conn = incoming.await?;
                    room.answer(conn).await
                })
                .await;
                drop(permit);
            });
        }
    }

    async fn answer(self: &Arc<Self>, conn: Connection) -> Result<()> {
        let (mut tx, mut rx) = conn.accept_bi().await?;
        let mut hello = [0u8; 18 + INFO];
        rx.read_exact(&mut hello).await?;
        let (kind, token, value) = (hello[0], &hello[1..17], hello[17]);
        let theirs = GameInfo::decode(&hello[18..]);
        let caller = conn.remote_id();
        let reply = async |tx: &mut SendStream, status: u8| -> Result<()> {
            let mut out = [0u8; 1 + INFO];
            out[0] = status;
            out[1..].copy_from_slice(&self.info.encode());
            tx.write_all(&out).await?;
            Ok(())
        };
        let refuse = async |tx: &mut SendStream, status: u8| -> Result<()> {
            reply(tx, status).await?;
            tx.finish()?;
            let _ = timeout(Duration::from_secs(3), conn.closed()).await;
            Ok(())
        };
        let same = |a: &[u8], b: &[u8]| a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0;

        if kind == b'P' {
            // The other guest. The host introduced us and both know the host's code.
            if self.slot() != Some(1) || value != 2 || !same(token, &self.token()) {
                return refuse(&mut tx, REFUSED).await;
            }
            reply(&mut tx, 1).await?;
            tx.finish()?;
            if let Some(warning) = self.info.compare(2, theirs) {
                (self.emit)(warning);
            }
            self.attach(2, conn);
            return Ok(());
        }
        if kind != b'H' || !same(token, &self.me.token) {
            return refuse(&mut tx, REFUSED).await;
        }
        if let Some(friend) = &self.friend {
            let friend = friend.secret.public();
            match self.slot() {
                Some(0) => {}
                // Both players entered each other's code. One rule decides on both PCs.
                None | Some(_) if caller == friend && self.ep.id() > friend => {
                    return refuse(&mut tx, YOU_HOST).await;
                }
                None if caller == friend => self.become_host(),
                None => return refuse(&mut tx, WAIT).await,
                Some(_) => return refuse(&mut tx, GUEST).await,
            }
        }
        let Some(slot) = self.assign(caller, value) else {
            return refuse(&mut tx, FULL).await;
        };
        reply(&mut tx, slot).await?;
        if let Some(warning) = self.info.compare(slot, theirs) {
            (self.emit)(warning);
        }
        self.attach(slot, conn.clone());
        // Keep telling this guest who else is here.
        let mut roster = self.roster.subscribe();
        tokio::spawn(async move {
            loop {
                let list = roster.borrow_and_update().clone();
                let mut msg = vec![list.len() as u8];
                for (slot, id) in list {
                    msg.push(slot);
                    msg.extend_from_slice(id.as_bytes());
                }
                if tx.write_all(&msg).await.is_err() || roster.changed().await.is_err() {
                    break;
                }
            }
        });
        Ok(())
    }

    fn become_host(&self) {
        self.slot.send_if_modified(|s| s.is_none() && { *s = Some(0); true });
    }

    /// Give a returning friend their old slot. `wanted` is set if their game already runs.
    fn assign(&self, caller: EndpointId, wanted: u8) -> Option<u8> {
        let mut owners = self.owners.lock().unwrap();
        let links = self.links.lock().unwrap();
        let free = |s: u8| {
            links.get(&s).is_none_or(|l| l.close_reason().is_some() || l.remote_id() == caller)
        };
        let mine = (1..3).find(|s| owners[*s as usize] == Some(caller));
        let slot = if wanted == 1 || wanted == 2 {
            Some(wanted).filter(|s| free(*s))
        } else {
            mine.or_else(|| (1..3).find(|s| owners[*s as usize].is_none() && free(*s)))
                .or_else(|| (1..3).find(|s| free(*s)))
        }?;
        for owner in owners.iter_mut().filter(|o| **o == Some(caller)) {
            *owner = None;
        }
        owners[slot as usize] = Some(caller);
        Some(slot)
    }

    // ---- joining and rejoining ----------------------------------------------------

    async fn call(&self, id: EndpointId, kind: u8, token: &[u8; 16], value: u8)
        -> Result<(Connection, RecvStream, u8, GameInfo)> {
        let conn = timeout(Duration::from_secs(20), self.ep.connect(id, ALPN)).await??;
        let mut hello = vec![kind];
        hello.extend_from_slice(token);
        hello.push(value);
        hello.extend_from_slice(&self.info.encode());
        let (rx, status, info) = timeout(Duration::from_secs(10), async {
            let (mut tx, mut rx) = conn.open_bi().await?;
            tx.write_all(&hello).await?;
            tx.finish()?;
            let mut answer = [0u8; 1 + INFO];
            rx.read_exact(&mut answer).await?;
            anyhow::Ok((rx, answer[0], GameInfo::decode(&answer[1..])))
        })
        .await??;
        Ok((conn, rx, status, info))
    }

    async fn join_loop(self: Arc<Self>) {
        let friend = self.friend.clone().expect("only called with a friend's code");
        let host = friend.secret.public();
        let mut last = None;
        let mut say = |event: Event| {
            if last.as_ref() != Some(&event) {
                (self.emit)(event.clone());
                last = Some(event);
            }
        };
        say(Event::Searching);
        let mut meeting = false;
        loop {
            // Our friend may have called us first and settled it.
            if self.slot() == Some(0) {
                return;
            }
            let wanted = self.slot().unwrap_or(NO_SLOT);
            let mut pause = Duration::from_secs(2);
            match self.call(host, b'H', &friend.token, wanted).await {
                Ok((conn, mut updates, slot @ 1..=2, theirs)) => {
                    // A later slot change would need a game restart, and the host never does that.
                    if self.slot().is_some_and(|s| s != slot) || self.slot() == Some(0) {
                        conn.close(1u32.into(), b"slot");
                        continue;
                    }
                    if let Some(warning) = self.info.compare(0, theirs) {
                        say(warning);
                    }
                    self.attach(0, conn.clone());
                    self.slot.send_if_modified(|s| s.is_none() && { *s = Some(slot); true });
                    // Keeps running without the host, so the guests stay together meanwhile.
                    if slot == 2 && !std::mem::replace(&mut meeting, true) {
                        tokio::spawn(self.clone().meet_other_guest());
                    }
                    while let Ok(count) = updates.read_u8().await {
                        let mut list = vec![];
                        for _ in 0..count.min(2) {
                            let mut raw = [0u8; 33];
                            if updates.read_exact(&mut raw).await.is_err() {
                                break;
                            }
                            if let Ok(id) = EndpointId::from_bytes(raw[1..].try_into().unwrap()) {
                                list.push((raw[0], id));
                            }
                        }
                        self.roster.send_replace(list);
                    }
                    conn.closed().await;
                    say(Event::Reconnecting);
                    pause = Duration::from_millis(700);
                }
                Ok((conn, _, status, _)) => {
                    conn.close(0u32.into(), b"");
                    match status {
                        YOU_HOST if self.slot().is_none() => {
                            self.become_host();
                            return;
                        }
                        GUEST => say(Event::Hint { text: "Your friend has joined another room. Use the same friend's code as them.".into() }),
                        FULL => say(Event::Hint { text: "That room already has three players. Trying again.".into() }),
                        REFUSED => {
                            self.fatal.send_replace(Some("Your friend's code was not accepted. Copy it again.".into()));
                            return;
                        }
                        _ => pause = Duration::from_millis(700),
                    }
                }
                Err(e) => {
                    let text = format!("{e:#}").to_lowercase();
                    if text.contains("application protocol") {
                        say(Event::Hint { text: "Your friend is using a different Steamless Co-op version. Everyone needs R6.".into() });
                    }
                }
            }
            sleep(pause).await;
        }
    }

    /// Guests also connect to each other directly. The second one always calls the first.
    async fn meet_other_guest(self: Arc<Self>) {
        let mut roster = self.roster.subscribe();
        loop {
            let other = roster.borrow_and_update().iter().find(|(s, _)| *s == 1).map(|(_, id)| *id);
            let linked = self.links.lock().unwrap().get(&1)
                .is_some_and(|l| l.close_reason().is_none() && Some(l.remote_id()) == other);
            if let (Some(id), false) = (other, linked) {
                if let Ok((conn, _, 1, theirs)) = self.call(id, b'P', &self.token(), 2).await {
                    if let Some(warning) = self.info.compare(1, theirs) {
                        (self.emit)(warning);
                    }
                    self.attach(1, conn);
                }
            }
            let _ = timeout(Duration::from_secs(2), roster.changed()).await;
        }
    }

    // ---- game traffic -------------------------------------------------------------

    fn attach(self: &Arc<Self>, slot: u8, conn: Connection) {
        if let Some(old) = self.links.lock().unwrap().insert(slot, conn.clone()) {
            old.close(3u32.into(), b"replaced");
        }
        (self.emit)(Event::Joined { slot });
        self.update_roster();
        let room = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = conn.closed() => {}
                _ = room.datagrams(slot, &conn) => {}
                _ = room.streams(slot, &conn) => {}
                _ = room.watch_route(slot, &conn) => {}
            }
            conn.close(0u32.into(), b"");
            let current = {
                let mut links = room.links.lock().unwrap();
                let current = links.get(&slot).is_some_and(|l| l.stable_id() == conn.stable_id());
                if current {
                    links.remove(&slot);
                }
                current
            };
            if current {
                (room.emit)(Event::Left { slot });
                room.update_roster();
            }
        });
    }

    fn update_roster(&self) {
        if self.slot() == Some(0) {
            let mut list: Roster =
                self.links.lock().unwrap().iter().map(|(s, l)| (*s, l.remote_id())).collect();
            list.sort_by_key(|(s, _)| *s);
            self.roster.send_replace(list);
        }
    }

    async fn watch_route(&self, slot: u8, conn: &Connection) {
        let mut last = None;
        loop {
            let direct = conn.paths().iter().find(|p| p.is_selected()).map(|p| p.is_ip());
            if direct.is_some() && direct != last {
                (self.emit)(Event::Route { slot, direct: direct.unwrap() });
                last = direct;
            }
            sleep(Duration::from_secs(1)).await;
        }
    }

    async fn datagrams(&self, slot: u8, conn: &Connection) {
        while let Ok(data) = conn.read_datagram().await {
            self.deliver(slot, &data).await;
        }
    }

    async fn deliver(&self, slot: u8, data: &[u8]) {
        let Some(local) = self.local.get() else { return };
        if data.is_empty() || data.len() > MAX_UDP {
            return;
        }
        if let Some(socket) = local.udp.get(&slot) {
            let _ = socket.send_to(data, local.game).await;
            if !self.remote_seen.swap(true, Ordering::Relaxed) {
                (self.emit)(Event::RemoteTraffic);
            }
        }
    }

    async fn streams(self: &Arc<Self>, slot: u8, conn: &Connection) {
        while let Ok((tx, mut rx)) = conn.accept_bi().await {
            let room = self.clone();
            tokio::spawn(async move {
                let tag = timeout(Duration::from_secs(8), rx.read_u8()).await??;
                match tag {
                    b'D' => {
                        let data = timeout(Duration::from_secs(5), rx.read_to_end(MAX_UDP)).await??;
                        room.deliver(slot, &data).await;
                    }
                    b'T' => {
                        let owner = room.clone();
                        let game = tokio::task::spawn_blocking(move || {
                            let local = owner.local.get().ok_or(std::io::ErrorKind::NotConnected)?;
                            (local.dial)()
                        })
                        .await??;
                        game.set_nonblocking(true)?;
                        splice(TcpStream::from_std(game)?, tx, rx).await;
                    }
                    _ => {}
                }
                anyhow::Ok(())
            });
        }
    }

    /// Connect the game. Call once, as soon as its sockets exist.
    pub fn connect_game(self: &Arc<Self>, local: Local) -> Result<()> {
        let slot = self.slot().context("no slot yet")?;
        let udp: HashMap<_, _> = local.udp.into_iter().map(|(p, s)| (p, Arc::new(s))).collect();
        let game = SocketAddr::from((Ipv4Addr::LOCALHOST, local.ports[slot as usize]));
        self.local
            .set(Attached { udp: udp.clone(), game, dial: local.dial })
            .map_err(|_| anyhow!("game already connected"))?;
        for (peer, socket) in udp {
            let room = self.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; MAX_UDP];
                loop {
                    // Windows reports a closed game port as an error here. It is harmless.
                    let Ok((len, from)) = socket.recv_from(&mut buf).await else {
                        sleep(Duration::from_millis(20)).await;
                        continue;
                    };
                    if from == game && len > 0 {
                        if !room.game_seen.swap(true, Ordering::Relaxed) {
                            (room.emit)(Event::LocalTraffic);
                        }
                        room.send_packet(peer, Bytes::copy_from_slice(&buf[..len]));
                    }
                }
            });
        }
        for (peer, listener) in local.tcp {
            let room = self.clone();
            tokio::spawn(async move {
                loop {
                    let Ok((game, _)) = listener.accept().await else {
                        sleep(Duration::from_millis(200)).await;
                        continue;
                    };
                    let Some(link) = room.link(peer) else { continue };
                    tokio::spawn(async move {
                        if let Ok(Ok((mut tx, rx))) = timeout(Duration::from_secs(5), link.open_bi()).await {
                            if tx.write_all(b"T").await.is_ok() {
                                splice(game, tx, rx).await;
                            }
                        }
                    });
                }
            });
        }
        Ok(())
    }

    fn link(&self, peer: u8) -> Option<Connection> {
        self.links.lock().unwrap().get(&peer).cloned()
    }

    fn send_packet(self: &Arc<Self>, peer: u8, data: Bytes) {
        let Some(link) = self.link(peer) else { return };
        if data.len() <= link.max_datagram_size().unwrap_or(0) {
            let _ = link.send_datagram(data);
            return;
        }
        let room = self.clone();
        tokio::spawn(async move {
            // Drop rather than queue, as a real network would.
            let Ok(_permit) = room.large.try_acquire() else { return };
            let _ = timeout(Duration::from_secs(5), async {
                let (mut tx, _) = link.open_bi().await?;
                tx.write_all(b"D").await?;
                tx.write_all(&data).await?;
                tx.finish()?;
                let _ = tx.stopped().await;
                anyhow::Ok(())
            })
            .await;
        });
    }
}

/// Copy one TCP connection over one stream, passing half-closes along.
async fn splice(game: TcpStream, mut tx: SendStream, mut rx: RecvStream) {
    let (mut from, mut to) = game.into_split();
    let out = async {
        let mut buf = vec![0u8; 32768];
        loop {
            let n = from.read(&mut buf).await?;
            if n == 0 {
                tx.finish()?;
                let _ = tx.stopped().await;
                return anyhow::Ok(());
            }
            tx.write_all(&buf[..n]).await?;
        }
    };
    let back = async {
        tokio::io::copy(&mut rx, &mut to).await?;
        to.shutdown().await?;
        anyhow::Ok(())
    };
    let _ = tokio::try_join!(out, back);
}

#[cfg(test)]
#[path = "room_tests.rs"]
mod tests;
