// SPDX-License-Identifier: GPL-3.0-only
mod audit;
#[cfg(target_os = "linux")]
mod egress;
mod gateway;
mod player;
mod tls;

use std::{
    ffi::{OsStr, OsString}, fs::File, io::{self, Read}, net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf}, process::ExitCode,
};

use route_b_wire::{Failure, emit};
use serde_json::json;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;

const USAGE: &str = "sco-route-b gateway --config FILE\n\
sco-route-b player --invite-file FILE --local-port PORT --local-peer-port PORT [--handoff-stdout]";

struct PlayerArgs {
    invite: PathBuf,
    local_port: u16,
    local_peer_port: u16,
    handoff_stdout: bool,
}

enum Command {
    Help,
    Gateway(PathBuf),
    Player(PlayerArgs),
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Option<Command> {
    match args.next()?.to_str()? {
        "--help" | "-h" if args.next().is_none() => Some(Command::Help),
        "gateway" => {
            if args.next()?.as_os_str() != OsStr::new("--config") {
                return None;
            }
            let file = args.next()?;
            args.next().is_none().then_some(Command::Gateway(file.into()))
        }
        "player" => {
            let (mut invite, mut local, mut peer) = (None, None, None);
            let mut handoff = false;
            while let Some(flag) = args.next() {
                match flag.to_str()? {
                    "--invite-file" if invite.is_none() => invite = Some(args.next()?.into()),
                    "--local-port" if local.is_none() => local = Some(args.next()?.to_str()?.parse().ok()?),
                    "--local-peer-port" if peer.is_none() => peer = Some(args.next()?.to_str()?.parse().ok()?),
                    "--handoff-stdout" if !handoff => handoff = true,
                    _ => return None,
                }
            }
            let local_port = local?;
            let local_peer_port = peer?;
            if local_peer_port == 0 || local_port == local_peer_port {
                return None;
            }
            Some(Command::Player(PlayerArgs { invite: invite?, local_port, local_peer_port, handoff_stdout: handoff }))
        }
        _ => None,
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    #[cfg(feature = "lab-diagnosis")]
    if let Err(reason) = route_b_wire::check_lab_variant() {
        failure(reason, false);
        route_b_wire::flush_status(std::time::Duration::from_millis(200));
        return ExitCode::FAILURE;
    }
    let result = match parse(std::env::args_os().skip(1)) {
        Some(Command::Help) => { println!("{USAGE}"); return ExitCode::SUCCESS; }
        Some(Command::Gateway(config)) => gateway::run(config).await,
        Some(Command::Player(args)) => player::run(args).await,
        None => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let exit = match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            failure(reason, false);
            if reason == Failure::AuditUnhealthy {
                ExitCode::from(3)
            } else {
                ExitCode::FAILURE
            }
        }
    };
    route_b_wire::flush_status(std::time::Duration::from_millis(200));
    exit
}

fn failure(reason: Failure, retrying: bool) {
    let message = if reason == Failure::NetworkLost && !retrying {
        "Couldn't reconnect. Join again to re-enter the session."
    } else {
        reason.message()
    };
    emit(json!({"event":"failure", "reason":reason, "message":message, "retrying":retrying}));
}

fn state(state: &'static str) {
    emit(json!({"event":"state", "state":state}));
}

fn read_bounded(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

fn local_udp(port: u16) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{setsockopt, SOL_SOCKET, SO_EXCLUSIVEADDRUSE};
        let enabled = 1i32;
        // A valid socket and integer option, before bind. Do not allow Windows reuse binds to
        // steal or split localhost traffic between listeners.
        let result = unsafe {
            setsockopt(socket.as_raw_socket() as _, SOL_SOCKET, SO_EXCLUSIVEADDRUSE,
                (&raw const enabled).cast(), size_of::<i32>() as i32)
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    socket.set_recv_buffer_size(65_536)?;
    socket.set_send_buffer_size(65_536)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into())?;
    UdpSocket::from_std(socket.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> impl Iterator<Item = OsString> + '_ {
        s.split_ascii_whitespace().map(OsString::from)
    }

    #[test]
    fn demands_explicit_distinct_loopback_peer() {
        assert!(parse(args("player --invite-file fixture --local-port 0")).is_none());
        assert!(parse(args("player --invite-file fixture --local-port 123 --local-peer-port 123")).is_none());
        assert!(parse(args("player --invite-file fixture --local-port 0 --local-peer-port 0")).is_none());
        assert!(matches!(
            parse(args("player --invite-file fixture --local-port 0 --local-peer-port 123")),
            Some(Command::Player(PlayerArgs { local_port: 0, local_peer_port: 123, .. }))
        ));
    }

    #[tokio::test]
    async fn helper_binds_only_loopback_and_cannot_reuse_its_bound_port() {
        let first = local_udp(0).unwrap();
        let bound = first.local_addr().unwrap();
        assert_eq!(bound.ip(), Ipv4Addr::LOCALHOST);
        assert!(local_udp(bound.port()).is_err());
    }
}
