//! Whom a database, its connections and its keys belong to: the service or one tenant.

use std::{borrow::Cow, sync::Arc};

use gk_proto::login;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Realm {
    Service,
    /// By its id, which is never used again.
    Tenant(i64),
}

impl Realm {
    /// How logs name the user: a service admin by the whole login, because one can also act in the
    /// log of a tenant.
    pub fn username(self, name: &str) -> Cow<'_, str> {
        match self {
            Self::Service => login::format(login::SERVICE, name).into(),
            Self::Tenant(_) => name.into(),
        }
    }

    /// The id by which logs name the user. A service admin has none there: in the log of a tenant it
    /// would read as that of one of its users.
    pub const fn user_id(self, id: i64) -> Option<i64> {
        match self {
            Self::Service => None,
            Self::Tenant(_) => Some(id),
        }
    }
}

/// What the service has decided about a tenant.
pub struct Standing {
    /// The first part of a login. The service has [`login::SERVICE`] there.
    pub slug: Arc<str>,
    pub name: Arc<str>,
    pub suspended: bool,
    /// Unix milliseconds.
    pub ends_at: Option<i64>,
    /// Quotas; `None` is unlimited.
    pub max_users: Option<u32>,
    pub max_connections: Option<u32>,
    pub max_providers: Option<u32>,
    /// Whether the endpoints of its own providers are reached at public addresses only.
    pub public_only: bool,
}

/// Why nobody may be connected to a tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Suspended,
    Ended,
}

impl Refusal {
    /// As the audit log names it.
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Suspended => "tenant_suspended",
            Self::Ended => "tenant_ended",
        }
    }
}

impl Standing {
    /// That of the service itself.
    pub fn service() -> Self {
        Self {
            slug: login::SERVICE.into(),
            name: "".into(),
            suspended: false,
            ends_at: None,
            max_users: None,
            max_connections: None,
            max_providers: None,
            public_only: false,
        }
    }
}
