//! Whom a database, its connections and its keys belong to: the service or one tenant.

use std::{borrow::Cow, num::NonZeroU32, sync::Arc};

use gk_proto::login;
use jiff::Timestamp;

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
    pub ends_at: Option<Timestamp>,
    /// Quotas; `None` is unlimited.
    pub max_users: Option<NonZeroU32>,
    pub max_connections: Option<NonZeroU32>,
    pub max_providers: Option<NonZeroU32>,
    pub public_only: bool,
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
