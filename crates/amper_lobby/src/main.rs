//! Newline-delimited JSON. First line is a guest name or a ticket redemption.
use amper_lobby::Server;
use amper_net::lobby::{Action, LobbyService, Update};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    time::Duration,
};

fn serve(server: Server, mut socket: TcpStream) -> io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(90)))?;
    socket.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut input = BufReader::new(socket.try_clone()?);
    let mut session: Option<amper_lobby::Session> = None;
    loop {
        let mut line = String::new();
        if input.by_ref().take(8192).read_line(&mut line)? == 0 {
            return Ok(());
        }
        if !line.ends_with('\n') {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let updates = if let Some(ref mut player) = session {
            LobbyService::send(player, serde_json::from_str::<Action>(&line)?);
            player.poll()
        } else {
            let name = line.trim();
            if let Some(token) = name.strip_prefix("redeem ") {
                return writeln!(socket, "{}", serde_json::to_string(&server.redeem(token))?);
            }
            match server.connect(name) {
                Ok(mut player) => {
                    let updates = player.poll();
                    session = Some(player);
                    updates
                }
                Err(e) => vec![Update::Error(e.into())],
            }
        };
        writeln!(socket, "{}", serde_json::to_string(&updates)?)?;
    }
}
/// `LOBBY_PLAYERS`: how many players the lobby takes at a time.
fn player_limit() -> Result<Option<usize>, Box<dyn std::error::Error + Send + Sync>> {
    match std::env::var("LOBBY_PLAYERS") {
        Ok(text) => match text.parse() {
            Ok(players @ 1..) => Ok(Some(players)),
            _ => Err("LOBBY_PLAYERS must be a whole number of at least 1".into()),
        },
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if std::env::args().nth(1).as_deref() == Some("--accounts") {
        use amper_lobby::authenticated::{Lobby, PLAYERS, Social};
        use std::env::var;
        let addr = var("LOBBY_BIND")?.parse()?;
        let tls =
            amper_net::transport::CertificateConfig::pem(var("LOBBY_CERT")?, var("LOBBY_TLS_KEY")?);
        let keys = serde_json::from_slice(&std::fs::read(var("LOBBY_KEYS")?)?)?;
        let game = var("LOBBY_GAME")?;
        let players = player_limit()?.unwrap_or(PLAYERS);
        let mut lobby = match var("LOBBY_ACCOUNTS") {
            Ok(origin) => {
                let ca = std::env::var_os("LOBBY_CA")
                    .map(std::fs::read)
                    .transpose()?;
                let key = std::fs::read_to_string(var("LOBBY_SOCIAL_KEY")?)?;
                let social = Social {
                    origin: &origin,
                    relay_key: key.trim().to_owned(),
                    ca: ca.as_deref(),
                };
                Lobby::bind_with_limit(addr, tls, keys, game, Some(social), players)?
            }
            Err(std::env::VarError::NotPresent) => {
                Lobby::bind_with_limit(addr, tls, keys, game, None, players)?
            }
            Err(e) => return Err(e.into()),
        };
        loop {
            lobby.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let addr = std::env::args()
        .nth(1)
        .ok_or_else(|| io::Error::other("usage: amper_lobby ADDRESS:PORT"))?;
    let listener = TcpListener::bind(addr)?;
    let mut server = Server::default();
    if let Some(players) = player_limit()? {
        server = server.with_player_limit(players);
    }
    accept(&server, listener.incoming());
    Ok(())
}

/// Serves every connection on its own thread. One that cannot be taken, for example when the process
/// is out of file descriptors, is skipped and the others go on.
fn accept(server: &Server, incoming: impl Iterator<Item = io::Result<TcpStream>>) {
    for socket in incoming {
        let server = server.clone();
        let started = socket.and_then(|socket| {
            std::thread::Builder::new().spawn(move || {
                let _ = serve(server, socket);
            })
        });
        if let Err(error) = started {
            let _ = writeln!(io::stderr(), "connection refused: {error}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_connection_that_fails_does_not_stop_the_lobby() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let (peer, _) = listener.accept().unwrap();
        let failed = io::Error::other("too many open files");
        accept(&Server::default(), [Err(failed), Ok(peer)].into_iter());
        client.write_all(b"sam\n").unwrap();
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        let updates: Vec<Update> = serde_json::from_str(&line).unwrap();
        assert!(matches!(updates[..], [Update::Social(_)]), "{line}");
    }

    #[test]
    fn guest_over_tcp() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let (peer, _) = listener.accept().unwrap();
        let server = Server::default();
        let worker = std::thread::spawn(move || serve(server, peer));
        client.write_all(b"sam\n\"CreateParty\"\n").unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        let mut lines = BufReader::new(client).lines();
        let reply = |s: String| serde_json::from_str::<Vec<Update>>(&s).unwrap().remove(0);
        assert!(
            matches!(reply(lines.next().unwrap().unwrap()),Update::Social(s) if s.party.is_none())
        );
        assert!(
            matches!(reply(lines.next().unwrap().unwrap()),Update::Social(s) if s.party.as_ref().unwrap().leader=="sam")
        );
        worker.join().unwrap().unwrap();
    }
}
