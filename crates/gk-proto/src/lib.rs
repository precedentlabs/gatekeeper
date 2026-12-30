//! What the `GateKeeper` server and its clients must agree on: the crypto profile, the invite
//! format, the join request and its reply, the username rule, login names, the rows of monthly
//! limits, which characters are safe to display, the names of the tunnel targets, per-channel zstd
//! framing and the framing of server-sent events.

pub mod compress;
pub mod crypto;
pub mod display;
pub mod invite;
pub mod join;
pub mod limits;
pub mod login;
pub mod private_file;
pub mod sse;
pub mod username;

/// The `direct-tcpip` host a logged-in client opens for a plain HTTP/1.1 channel.
pub const TUNNEL_HOST: &str = "gatekeeper";
/// The `direct-tcpip` host a logged-in client opens for a per-channel zstd-compressed stream.
pub const TUNNEL_ZSTD_HOST: &str = "gatekeeper-zstd";
/// The `direct-tcpip` host a joining client opens to redeem its invite (never compressed).
pub const JOIN_HOST: &str = "join";
/// The port that goes with [`TUNNEL_HOST`], [`TUNNEL_ZSTD_HOST`] and [`JOIN_HOST`].
pub const TUNNEL_PORT: u32 = 80;
/// The SSH username that accepts any key but only reaches [`JOIN_HOST`].
pub const JOIN_USER: &str = "join";

/// Transport framing on an authenticated tunnel channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelMode {
    /// Raw HTTP/1.1 bytes.
    Plain,
    /// One RFC 8878 zstd frame per direction; see [`compress::ZstdStream`].
    Zstd,
}
