//! TCP keepalive of the client connections.
//!
//! The Freenove client sends nothing while a key is held and polls the
//! battery only every 60 s. When the Wi-Fi drops without a TCP reset, the
//! connection stays half-open: without keepalive, the server only notices it
//! through the application idle timeout (75 s by default), all that time with
//! the rover possibly driving until the command timeout stops it.
//!
//! With short keepalive delays the kernel probes a silent peer after
//! `idle`, then every `interval`, and resets the connection after `count`
//! unanswered probes: the next socket read fails, the server sends
//! [`Command::LinkLost`](terrarover_core::Command::LinkLost) within
//! `idle + interval × count` (5 s with the defaults).
//!
//! Keepalive only probes an **idle** connection. When telemetry is waiting
//! for an acknowledgement, the kernel retransmits instead, for up to about
//! 15 minutes; `TCP_USER_TIMEOUT` is therefore set to the same total delay,
//! so that unacknowledged data also ends the connection in time.
//!
//! These options are Linux-specific (`TCP_KEEPIDLE`, `TCP_KEEPINTVL`,
//! `TCP_KEEPCNT`, `TCP_USER_TIMEOUT`); elsewhere [`apply`] does nothing and
//! returns [`KeepaliveSupport::Unsupported`], the idle timeout remaining the
//! only protection.

use std::net::TcpStream;
use std::time::Duration;

/// Keepalive delays of an accepted client connection.
///
/// The kernel counts in whole seconds: `idle` and `interval` are rounded up
/// to the next second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TcpKeepalive {
    /// Silence before the first probe (`TCP_KEEPIDLE`).
    pub idle: Duration,
    /// Delay between two probes (`TCP_KEEPINTVL`).
    pub interval: Duration,
    /// Unanswered probes before the connection is reset (`TCP_KEEPCNT`).
    pub count: u32,
}

impl Default for TcpKeepalive {
    /// 2 s, 1 s, 3 probes: a dead peer is detected in about 5 s, while a
    /// live one answers a probe within a few milliseconds on a LAN.
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(2),
            interval: Duration::from_secs(1),
            count: 3,
        }
    }
}

impl TcpKeepalive {
    /// Longest delay before a dead peer is detected:
    /// `idle + interval × count`, saturating.
    ///
    /// The kernel takes `TCP_KEEPIDLE` and `TCP_KEEPINTVL` in whole seconds,
    /// so each term is rounded up to the second here: the derived
    /// `TCP_USER_TIMEOUT` must never fire before the keepalive probes have
    /// actually run.
    #[must_use]
    pub fn detection_delay(&self) -> Duration {
        let idle = ceil_to_secs(self.idle);
        let interval = ceil_to_secs(self.interval);
        interval
            .checked_mul(self.count)
            .and_then(|probes| idle.checked_add(probes))
            .unwrap_or(Duration::MAX)
    }
}

/// Rounds `d` up to a whole number of seconds, saturating at [`Duration::MAX`].
fn ceil_to_secs(d: Duration) -> Duration {
    let secs = d.as_secs().saturating_add(u64::from(d.subsec_nanos() > 0));
    Duration::from_secs(secs)
}

/// Outcome of [`apply`] when no error occurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepaliveSupport {
    /// Every option was set.
    Applied,
    /// The platform has no fine keepalive control; nothing was set.
    Unsupported,
}

/// Enables keepalive with `settings` on `stream`, plus a matching
/// `TCP_USER_TIMEOUT` (see the module documentation).
///
/// # Errors
/// The first `setsockopt` that failed (e.g. a value refused by the kernel:
/// `idle` above 32 767 s, `count` above 127). The caller logs it and keeps
/// serving: keepalive only shortens the detection of a dead peer.
#[cfg(target_os = "linux")]
pub fn apply(stream: &TcpStream, settings: &TcpKeepalive) -> std::io::Result<KeepaliveSupport> {
    use rustix::net::sockopt;

    sockopt::set_tcp_keepidle(stream, settings.idle)?;
    sockopt::set_tcp_keepintvl(stream, settings.interval)?;
    sockopt::set_tcp_keepcnt(stream, settings.count)?;
    // Milliseconds, saturated: an absurdly long delay only means "never".
    let user_timeout = u32::try_from(settings.detection_delay().as_millis()).unwrap_or(u32::MAX);
    sockopt::set_tcp_user_timeout(stream, user_timeout)?;
    // Enabled last, once the delays are right: the kernel arms the timer
    // with the current `TCP_KEEPIDLE` when `SO_KEEPALIVE` is switched on.
    sockopt::set_socket_keepalive(stream, true)?;
    Ok(KeepaliveSupport::Applied)
}

/// Non-Linux fallback: nothing is set (see the module documentation).
///
/// # Errors
/// Never; the signature matches the Linux version.
#[cfg(not(target_os = "linux"))]
pub fn apply(_stream: &TcpStream, _settings: &TcpKeepalive) -> std::io::Result<KeepaliveSupport> {
    Ok(KeepaliveSupport::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// Accepted side of a loopback connection (plus the client, kept open).
    fn accepted_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (accepted, _) = listener.accept().unwrap();
        (accepted, client)
    }

    #[test]
    fn detection_delay_sums_idle_and_probes() {
        assert_eq!(
            TcpKeepalive::default().detection_delay(),
            Duration::from_secs(5)
        );
        let huge = TcpKeepalive {
            idle: Duration::MAX,
            interval: Duration::from_secs(1),
            count: 1,
        };
        assert_eq!(huge.detection_delay(), Duration::MAX);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn options_are_set_on_the_socket() {
        use rustix::net::sockopt;

        let (accepted, _client) = accepted_pair();
        let settings = TcpKeepalive {
            idle: Duration::from_secs(4),
            // Rounded up to whole seconds by the kernel interface.
            interval: Duration::from_millis(1_500),
            count: 5,
        };
        assert_eq!(
            apply(&accepted, &settings).unwrap(),
            KeepaliveSupport::Applied
        );
        assert!(sockopt::socket_keepalive(&accepted).unwrap());
        assert_eq!(
            sockopt::tcp_keepidle(&accepted).unwrap(),
            Duration::from_secs(4)
        );
        assert_eq!(
            sockopt::tcp_keepintvl(&accepted).unwrap(),
            Duration::from_secs(2)
        );
        assert_eq!(sockopt::tcp_keepcnt(&accepted).unwrap(), 5);
        assert_eq!(sockopt::tcp_user_timeout(&accepted).unwrap(), 14_000);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn values_refused_by_the_kernel_are_errors() {
        let (accepted, _client) = accepted_pair();
        let settings = TcpKeepalive {
            count: 1_000,
            ..TcpKeepalive::default()
        };
        assert!(apply(&accepted, &settings).is_err());
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn other_platforms_degrade_to_nothing() {
        let (accepted, _client) = accepted_pair();
        assert_eq!(
            apply(&accepted, &TcpKeepalive::default()).unwrap(),
            KeepaliveSupport::Unsupported
        );
    }
}
