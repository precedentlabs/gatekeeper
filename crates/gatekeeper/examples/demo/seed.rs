//! Puts the made-up company of `company.json` into the database, with what has happened so far.

use std::{
    collections::hash_map::Entry,
    net::{IpAddr, SocketAddr},
    num::NonZeroU32,
    sync::Arc,
};

use anyhow::Context as _;
use foldhash::HashMap;
use gatekeeper::{
    audit::Actor,
    catalog::{ApiSet, AuthStyle, Kind},
    discovery,
    error::ApiError,
    prices::Prices,
    seal::Cipher,
    server::FirstTenant,
    state::AppState,
    store::{
        groups::{self, GroupUpdate},
        keys::{self, NewKey},
        models::{self, ModelUpdate, ServedBy},
        policies,
        prices::{self, PriceRow},
        providers::{self, ApiKeyUpdate, EndpointUpdate},
        usage, users,
    },
};
use gk_policy::{Block, BlockSettings, Edge, Policy, Target};
use gk_proto::crypto;
use jiff::{SignedDuration, Timestamp};
use rand::{SeedableRng as _, rngs::StdRng};
use rusqlite::Transaction;
use russh::keys::PrivateKey;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::past;

pub const TIMEZONE: &str = "Europe/Berlin";

pub const ORGANIZATION: FirstTenant<'_> = FirstTenant {
    slug: "acme",
    name: "Acme",
};

/// The first of the people is the admin, the second one has the everyday tunnel.
#[derive(Deserialize)]
#[serde(bound(deserialize = "'de: 'static"))] // it borrows from `include_str!`
struct Company {
    people: Vec<Person>,
    groups: Vec<&'static str>,
    endpoints: Vec<Endpoint>,
    models: Vec<Model>,
    policies: Vec<Drawing>,
}

#[derive(Clone, Copy, Deserialize)]
struct Person {
    username: &'static str,
    name: &'static str,
    group: Option<&'static str>,
    /// On a working day.
    requests: u32,
}

#[derive(Deserialize)]
struct Endpoint {
    provider: &'static str,
    /// Also its folder at the model server.
    name: &'static str,
    kind: Kind,
    auth_style: AuthStyle,
    apis: ApiSet,
    weight: NonZeroU32,
    max_running: Option<NonZeroU32>,
}

#[derive(Deserialize)]
struct Model {
    provider: &'static str,
    name: &'static str,
    display_name: String,
    description: String,
    upstream_name: String,
    endpoints: Vec<&'static str>,
    /// Input, cache read, cache write and output, in micro-USD per 1M tokens.
    prices: [Option<i64>; 4],
}

/// A policy that names what it is about.
#[derive(Deserialize)]
#[serde(bound(deserialize = "'de: 'static"))] // it borrows from `include_str!`
struct Drawing {
    name: String,
    blocks: Vec<DrawnBlock>,
    links: Vec<[String; 2]>,
}

#[derive(Deserialize)]
struct DrawnBlock {
    kind: &'static str,
    name: &'static str,
    x: f64,
    y: f64,
    /// Those that are not inherited.
    settings: Map<String, Value>,
}

/// Someone with one of their keys.
pub struct Who {
    pub user_id: i64,
    pub username: &'static str,
    pub group: Option<&'static str>,
    pub requests: u32,
    pub key_id: i64,
    pub is_admin: bool,
    pub fingerprint: Arc<str>,
    pub ip: IpAddr,
}

pub struct Login {
    pub username: &'static str,
    pub key: Arc<PrivateKey>,
    pub is_admin: bool,
}

/// Stores everything and puts it into force. Returns the logins of the everyday and admin tunnel.
pub async fn fill(state: &AppState, server: SocketAddr) -> anyhow::Result<[Login; 2]> {
    let company: Company = serde_json::from_str(include_str!("company.json"))?;
    let new_key = || crypto::generate_key().map(Arc::new);
    let admin = Login {
        username: company.people[0].username,
        key: new_key()?,
        is_admin: true,
    };
    let everyday = Login {
        username: company.people[1].username,
        key: new_key()?,
        is_admin: false,
    };
    let mut keys = Vec::with_capacity(company.people.len() + 1);
    for person in &company.people {
        let is_shown = person.username == everyday.username;
        let key = if is_shown {
            Arc::clone(&everyday.key)
        } else {
            new_key()?
        };
        keys.push((*person, key, false));
    }
    keys.push((company.people[0], Arc::clone(&admin.key), true));

    let now = Timestamp::now();
    let cipher = Arc::clone(&state.cipher);
    let found = move |t: &Transaction<'_>| {
        let at = now - days(120);
        let people = add_people(t, at, &keys)?;
        let by = people
            .last()
            .map_or_else(Actor::default, |admin| admin.actor(at));
        Founding {
            t,
            at,
            by,
            ids: HashMap::default(),
        }
        .add(&company, &people, server, &cipher)?;
        Ok::<_, ApiError>(people)
    };
    let people = state.db.write(found).await?;
    state.reload().await?;
    for provider in state.db.read(providers::list).await? {
        for endpoint in provider.endpoints {
            let found = discovery::discover(state, endpoint.id).await?;
            let store = move |t: &Transaction<'_>| found.store(t, now, endpoint.id);
            state.db.write(store).await?;
        }
    }

    // Always the same numbers, so that two screenshots differ only by the date.
    let mut rng = StdRng::seed_from_u64(20);
    let shifts = past::shifts(&mut rng, now, &people)?;
    let used = past::usage(&mut rng, now, &shifts, &state.live.load().catalog)?;
    let logins: Vec<_> = shifts.iter().map(|s| (s.who.key_id, s.from)).collect();
    let write = move |t: &Transaction<'_>| {
        for (key_id, at) in logins {
            keys::set_last_used(t, key_id, at)?; // the last one stays
        }
        Ok::<_, ApiError>(usage::insert(t, &used)?)
    };
    state.db.write(write).await?;
    state.reload().await?;
    Ok([everyday, admin])
}

/// Stores a service admin and returns the login.
pub async fn service_admin(state: &AppState) -> anyhow::Result<Login> {
    let username = "anna.berger";
    let key = Arc::new(crypto::generate_key()?);
    let public_key = key.public_key().clone();
    let add = move |t: &Transaction<'_>| {
        let (now, by) = (Timestamp::now(), Actor::default());
        let user_id = users::create(t, now, by, (username, "Anna Berger", None), None)?;
        let key = NewKey {
            name: "laptop",
            public_key: &public_key,
            is_admin: true,
        };
        keys::add(t, now, by, user_id, &key)
    };
    state.db.write(add).await?;
    Ok(Login {
        username,
        key,
        is_admin: true,
    })
}

const fn days(count: i64) -> SignedDuration {
    SignedDuration::from_hours(24 * count)
}

impl Who {
    /// As the server numbers connections: by the time of the login.
    pub fn conn_id(at: Timestamp) -> u64 {
        u64::try_from(at.as_second() * 100_000).unwrap_or(0)
    }

    fn actor(&self, connected: Timestamp) -> Actor<'_> {
        Actor {
            user_id: Some(self.user_id),
            username: Some(self.username),
            key_fingerprint: Some(&self.fingerprint),
            conn_id: Some(Self::conn_id(connected)),
            ip: Some(self.ip),
        }
    }
}

/// Of someone with two keys, the admin key comes last.
fn add_people(
    t: &Transaction<'_>,
    at: Timestamp,
    keys: &[(Person, Arc<PrivateKey>, bool)],
) -> Result<Vec<Who>, ApiError> {
    let mut people = Vec::with_capacity(keys.len());
    for (host, (person, key, is_admin)) in (11..).zip(keys) {
        let &Person {
            username,
            name,
            group,
            requests,
        } = person;
        let user_id = match users::by_username(t, username) {
            Err(ApiError::NotFound) => {
                users::create(t, at, Actor::default(), (username, name, None), None)
            }
            user => user.map(|user| user.id),
        }?;
        let key = NewKey {
            name: if *is_admin { "laptop, admin" } else { "laptop" },
            public_key: key.public_key(),
            is_admin: *is_admin,
        };
        people.push(Who {
            user_id,
            username,
            group,
            requests: if *is_admin { 0 } else { requests },
            key_id: keys::add(t, at, Actor::default(), user_id, &key)?,
            is_admin: *is_admin,
            fingerprint: crypto::fingerprint(key.public_key).to_string().into(),
            ip: IpAddr::from([10, 20, 4, host]),
        });
    }
    Ok(people)
}

/// Everything that is set up at the start.
struct Founding<'a> {
    t: &'a Transaction<'a>,
    at: Timestamp,
    by: Actor<'a>,
    /// By kind and name.
    ids: HashMap<(&'static str, &'static str), i64>,
}

impl Founding<'_> {
    fn id(&self, kind: &'static str, name: &'static str) -> Result<i64, ApiError> {
        let id = self.ids.get(&(kind, name)).copied();
        let id = id.with_context(|| format!("company.json: no {kind} {name}"));
        Ok(id?)
    }

    fn add(
        mut self,
        company: &Company,
        people: &[Who],
        server: SocketAddr,
        cipher: &Cipher,
    ) -> Result<(), ApiError> {
        let Self { t, at, by, .. } = self;
        self.ids.extend(
            people
                .iter()
                .map(|who| (("user", who.username), who.user_id)),
        );
        for name in &company.groups {
            let is_member = |who: &&Who| who.group == Some(name) && !who.is_admin;
            let group = GroupUpdate {
                name: (*name).to_owned(),
                user_ids: people
                    .iter()
                    .filter(is_member)
                    .map(|who| who.user_id)
                    .collect(),
            };
            self.ids
                .insert(("group", name), groups::create(t, at, by, &group)?);
        }
        for endpoint in &company.endpoints {
            self.add_endpoint(endpoint, server, cipher)?;
        }
        for model in &company.models {
            self.add_model(model)?;
        }
        for (sort, policy) in (0..).zip(&company.policies) {
            policies::create(t, at, by, self.policy(policy, sort)?)?;
        }
        Ok(())
    }

    fn add_endpoint(
        &mut self,
        endpoint: &Endpoint,
        server: SocketAddr,
        cipher: &Cipher,
    ) -> Result<(), ApiError> {
        let Self { t, at, by, .. } = *self;
        let &Endpoint {
            provider,
            name,
            kind,
            auth_style,
            apis,
            weight,
            max_running,
        } = endpoint;
        if let Entry::Vacant(entry) = self.ids.entry(("provider", provider)) {
            entry.insert(providers::create(t, at, by, provider, None)?);
        }
        let update = EndpointUpdate {
            name,
            kind,
            base_url: &format!("http://{server}/{name}/v1"),
            api_key: match auth_style {
                AuthStyle::None => ApiKeyUpdate::Remove,
                _ => ApiKeyUpdate::Set {
                    api_key: "demo",
                    cipher,
                },
            },
            auth_style,
            apis,
            priority: 0,
            weight,
            max_running,
            enabled: true,
        };
        let id = providers::create_endpoint(t, at, by, self.id("provider", provider)?, &update)?;
        self.ids.insert(("endpoint", name), id);
        Ok(())
    }

    fn add_model(&mut self, model: &Model) -> Result<(), ApiError> {
        let Self { t, at, by, .. } = *self;
        let endpoints = model.endpoints.iter().map(|name| self.id("endpoint", name));
        let endpoints = endpoints.collect::<Result<Vec<_>, _>>()?;
        let served_by = endpoints.iter().map(|&endpoint_id| ServedBy {
            endpoint_id,
            upstream_name: model.upstream_name.clone(),
        });
        let update = ModelUpdate {
            public_name: model.name.to_owned(),
            display_name: model.display_name.clone(),
            description: model.description.clone(),
            published: true,
            endpoints: served_by.collect(),
        };
        let model_id = models::create(t, at, by, self.id("provider", model.provider)?, &update)?;
        self.ids.insert(("model", model.name), model_id);
        let [input, cache_read, cache_write, output] = model.prices;
        let prices = Prices {
            input,
            cache_read,
            cache_write,
            output,
        };
        prices::put(t, at, by, &[PriceRow { model_id, prices }])
    }

    fn policy(&self, drawing: &Drawing, sort: i64) -> Result<Policy, ApiError> {
        let mut blocks = Vec::with_capacity(drawing.blocks.len());
        for DrawnBlock {
            kind,
            name,
            x,
            y,
            settings,
        } in &drawing.blocks
        {
            let target = json!({ "kind": kind, (format!("{kind}_id")): self.id(kind, name)? });
            let mut all = json!(BlockSettings::default());
            for (key, value) in settings {
                all[key] = value.clone();
            }
            blocks.push(Block {
                id: Uuid::new_v4(),
                target: parse::<Target>(target)?,
                settings: parse(all)?,
                x: *x,
                y: *y,
            });
        }
        let id = |name: &str| {
            let block = drawing
                .blocks
                .iter()
                .zip(&blocks)
                .find(|(block, _)| block.name == name);
            block.map_or(Uuid::nil(), |(_, block)| block.id)
        };
        let edges = drawing.links.iter().map(|[from, to]| Edge {
            from: id(from),
            to: id(to),
        });
        Ok(Policy {
            id: Uuid::nil(), // the store gives it one
            name: drawing.name.clone(),
            timezone: TIMEZONE.to_owned(),
            enabled: true,
            sort,
            version: 1,
            edges: edges.collect(),
            blocks,
        })
    }
}

fn parse<T: for<'de> Deserialize<'de>>(value: Value) -> Result<T, ApiError> {
    serde_json::from_value(value).map_err(|error| anyhow::Error::from(error).into())
}
