// SPDX-License-Identifier: MIT
//! TCP: listeners, connection limits, reads with a deadline and an orderly close.

use crate::lock;
use socket2::{SockRef, TcpKeepalive};
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::time::timeout;

/// Loopback and the private ranges of RFC 1918.
pub fn is_local(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(ip) if ip.is_loopback() || ip.is_private())
}

pub fn listen(ip: IpAddr, port: u16) -> io::Result<TcpListener> {
    let address = SocketAddr::new(ip, port);
    let socket = if ip.is_ipv4() { TcpSocket::new_v4()? } else { TcpSocket::new_v6()? };
    socket.set_reuseaddr(true)?;
    socket
        .bind(address)
        .and_then(|()| socket.listen(256))
        .map_err(|error| io::Error::new(error.kind(), format!("cannot listen on TCP {address}: {error}")))
}

/// The next connection. Errors of `accept` (too many open files, a client that is gone) are waited out.
pub async fn accept(listener: &TcpListener) -> (TcpStream, SocketAddr) {
    loop {
        match listener.accept().await {
            Ok(accepted) => return accepted,
            Err(error) => {
                log::warn!("cannot accept a connection: {error}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

/// Small answers go out at once, and the connection ends when the other computer has not answered for `seconds`: asleep,
/// switched off, or with another address. Without this the player's name would stay taken for as long as a quiet
/// connection may live.
pub fn prepare(stream: &TcpStream, seconds: u64) -> io::Result<()> {
    let socket = SockRef::from(stream);
    let part = |of: u64| Duration::from_secs((seconds / of).max(1));
    socket.set_tcp_nodelay(true)?;
    socket.set_tcp_keepalive(&TcpKeepalive::new().with_time(part(2)).with_interval(part(6)).with_retries(3))?;
    // The same for what was sent and is not confirmed: the system would try again for a quarter of an hour.
    socket.set_tcp_user_timeout(Some(part(1)))
}

#[derive(Default)]
struct Counts {
    total: u64,
    per_ip: HashMap<IpAddr, u64>,
}

/// The open connections of the game services or of the website, per address and together.
#[derive(Clone, Default)]
pub struct Connections(Arc<Mutex<Counts>>);

/// One counted connection, until dropped.
pub struct Slot {
    counts: Connections,
    ip: IpAddr,
}

impl Connections {
    /// Counts another one, unless there are `most` already or `each` from this address.
    pub fn enter(&self, ip: IpAddr, most: u64, each: u64) -> Option<Slot> {
        let mut counts = lock(&self.0);
        if counts.total >= most || counts.per_ip.get(&ip).copied().unwrap_or(0) >= each {
            return None;
        }
        counts.total += 1;
        *counts.per_ip.entry(ip).or_default() += 1;
        Some(Slot { counts: self.clone(), ip })
    }

    pub fn total(&self) -> u64 {
        lock(&self.0).total
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut counts = lock(&self.counts.0);
        counts.total -= 1;
        if let Some(count) = counts.per_ip.get_mut(&self.ip) {
            *count -= 1;
            if *count == 0 {
                counts.per_ip.remove(&self.ip);
            }
        }
    }
}

/// Reads exactly `N` bytes within `seconds`.
pub async fn read_array<const N: usize>(stream: &mut TcpStream, seconds: u64) -> io::Result<[u8; N]> {
    let mut out = [0; N];
    read_exact(stream, &mut out, seconds).await?;
    Ok(out)
}

pub async fn read_exact(stream: &mut TcpStream, out: &mut [u8], seconds: u64) -> io::Result<()> {
    timeout(Duration::from_secs(seconds), stream.read_exact(out)).await??;
    Ok(())
}

pub async fn write_all(stream: &mut TcpStream, data: &[u8], seconds: u64) -> io::Result<()> {
    timeout(Duration::from_secs(seconds), stream.write_all(data)).await??;
    Ok(())
}

/// Reads until `end` is in the buffer: the bytes up to and including it, and what came after it. More than `limit`
/// bytes without it is an error of kind `InvalidData`.
pub async fn read_until(
    stream: &mut TcpStream,
    start: &[u8],
    end: &[u8],
    limit: usize,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut buffer = start.to_vec();
    let mut searched = 0;
    loop {
        if let Some(at) = buffer[searched..].windows(end.len()).position(|window| window == end) {
            let rest = buffer.split_off(searched + at + end.len());
            return Ok((buffer, rest));
        }
        searched = buffer.len().saturating_sub(end.len() - 1);
        if buffer.len() > limit {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if stream.read_buf(&mut buffer).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
}

/// Ends a connection so that what was written arrives: a plain close with unread input would reset it.
pub async fn finish(mut stream: TcpStream) {
    let _ = timeout(Duration::from_secs(2), async {
        stream.shutdown().await?;
        let mut rest = [0; 4096];
        for _ in 0..64 {
            if stream.read(&mut rest).await? == 0 {
                break;
            }
        }
        io::Result::Ok(())
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connections_are_counted() {
        let connections = Connections::default();
        let (a, b) = (IpAddr::from([10, 0, 0, 1]), IpAddr::from([10, 0, 0, 2]));
        let first = connections.enter(a, 3, 2).unwrap();
        let _second = connections.enter(a, 3, 2).unwrap();
        assert!(connections.enter(a, 3, 2).is_none());
        let _third = connections.enter(b, 3, 2).unwrap();
        assert!(connections.enter(b, 3, 2).is_none());
        drop(first);
        assert_eq!(connections.total(), 2);
        assert!(connections.enter(a, 3, 2).is_some());
    }

    #[test]
    fn local_addresses() {
        for ip in ["127.0.0.1", "127.9.8.7", "10.1.2.3", "172.31.0.1", "192.168.1.1"] {
            assert!(is_local(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "172.32.0.1", "100.64.0.1", "169.254.1.1", "::1"] {
            assert!(!is_local(ip.parse().unwrap()), "{ip}");
        }
    }

    #[tokio::test]
    async fn read_until_finds_a_split_end() {
        let listener = listen("127.0.0.1".parse().unwrap(), 0).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (mut stream, _) = accept(&listener).await;
        client.write_all(b"one\r").await.unwrap();
        let writer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            client.write_all(b"\nrest").await.unwrap();
            client
        });
        let (head, rest) = read_until(&mut stream, b"0", b"\r\n", 100).await.unwrap();
        assert_eq!((head.as_slice(), rest.as_slice()), (b"0one\r\n".as_slice(), b"rest".as_slice()));
        let mut client = writer.await.unwrap();
        client.write_all(&[b'x'; 300]).await.unwrap();
        let error = read_until(&mut stream, b"", b"\r\n", 100).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
