// SPDX-License-Identifier: MIT
//! What the two UDP services share. Each runs on its own thread with a blocking socket, so nothing else the server
//! does (a password check, a slow disk) delays a relayed game.

use crate::core::limits::{Buckets, Limits};
use crate::core::metrics::Metrics;
use crate::core::net::is_local;
use crate::lock;
use socket2::{Domain, Protocol, Socket, Type};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long a socket waits for a packet before its service looks at the time and whether to stop.
const PAUSE: Duration = Duration::from_millis(500);
/// Room for the packets that arrive while the thread is not scheduled.
const BUFFER: usize = 4 << 20;

/// Packet budget per address, shared by both services.
pub struct Gate {
    internet: bool,
    buckets: Mutex<Buckets<Ipv4Addr>>,
    metrics: Arc<Metrics>,
}

impl Gate {
    pub fn new(internet: bool, limits: &Limits, metrics: Arc<Metrics>) -> Self {
        let rate = limits.udp_packets_per_ip;
        Self { internet, buckets: Mutex::new(Buckets::new(rate, rate * 2)), metrics }
    }

    /// Relay frames cost a fraction: their session has a budget of its own.
    pub fn admit(&self, ip: Ipv4Addr, cost: f64) -> bool {
        let admitted = (self.internet || is_local(ip.into())) && lock(&self.buckets).take(ip, cost);
        if !admitted {
            self.metrics.udp_refused.one();
        } else if cost >= 1.0 {
            self.metrics.udp_packets.one();
        }
        admitted
    }

    pub fn tidy(&self) {
        lock(&self.buckets).tidy();
    }
}

pub fn bind(ip: Ipv4Addr, port: u16) -> io::Result<UdpSocket> {
    let address = SocketAddrV4::new(ip, port);
    let open = || {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        socket.bind(&address.into())?;
        // The system may give less; the service works with that too.
        let _ = socket.set_recv_buffer_size(BUFFER);
        let _ = socket.set_send_buffer_size(BUFFER);
        socket.set_read_timeout(Some(PAUSE))?;
        Ok(UdpSocket::from(socket))
    };
    open().map_err(|error: io::Error| io::Error::new(error.kind(), format!("cannot listen on UDP {address}: {error}")))
}

/// Hands every packet to `packet` until `stop`; `idle` runs about twice a second at the latest.
pub fn run(socket: &UdpSocket, stop: &AtomicBool, mut packet: impl FnMut(&[u8], SocketAddrV4), mut idle: impl FnMut()) {
    let mut buffer = [0; 4096];
    let mut last = std::time::Instant::now();
    while !stop.load(Ordering::Relaxed) {
        match socket.recv_from(&mut buffer) {
            Ok((size, SocketAddr::V4(from))) => packet(&buffer[..size], from),
            Ok(_) => {}
            Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            // Linux reports a player's closed port here; the next packet is fine.
            Err(error) if matches!(error.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::Interrupted) => {}
            Err(error) => {
                log::warn!("UDP: {error}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        if last.elapsed() >= PAUSE {
            last = std::time::Instant::now();
            idle();
        }
    }
}
