//! Puts the made-up service of `company.json` and its two organizations into the databases, with what
//! has happened so far.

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
    server::{FirstTenant, create_tenant},
    state::AppState,
    store::{
        self,
        assignments::{self, AssignmentUpdate},
        groups::{self, GroupUpdate},
        keys::{self, NewKey},
        mirror,
        models::{self, ModelUpdate, ServedBy},
        policies,
        prices::{self, PriceRow},
        providers::{self, ApiKeyUpdate, EndpointUpdate},
        seats::{self, NewSeats},
        tenants::TenantUpdate,
        usage, users,
    },
    tenants::Tenants,
};
use gk_policy::{Block, BlockSettings, Edge, Limit, Policy, Target};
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

const SCHOOL: FirstTenant<'_> = FirstTenant {
    slug: "lakeside",
    name: "Lakeside School",
};

#[derive(Deserialize)]
#[serde(bound(deserialize = "'de: 'static"))] // it borrows from `include_str!`
struct Demo {
    #[serde(flatten)]
    company: Company,
    /// What both organizations can use, on the terms of `assignments`.
    service: Company,
    assignments: Vec<(String, AssignmentUpdate)>,
    school: Company,
}

/// The first of the people is the admin, the second one has the everyday tunnel.
#[derive(Default, Deserialize)]
#[serde(default, bound(deserialize = "'de: 'static"))] // it borrows from `include_str!`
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

/// Fills the service and both organizations. Returns the logins of the everyday, admin and service
/// tunnel.
pub async fn fill(tenants: &Tenants, server: SocketAddr) -> anyhow::Result<[Login; 3]> {
    let demo: Demo = serde_json::from_str(include_str!("company.json"))?;
    let now = Timestamp::now();
    let at = now - days(120);
    let service = &tenants.service.state;
    let service_login = service_admin(service, at).await?;
    found(service, demo.service, Vec::new(), (server, at)).await?;

    let shared = Arc::clone(&service.shared);
    let add_school = move |t: &Transaction<'_>| {
        let by = Actor::default();
        let terms = TenantUpdate {
            name: SCHOOL.name.to_owned(),
            company: "Lakeside High School".to_owned(),
            contact: "Vera Lind".to_owned(),
            email: "vera.lind@lakeside.example".to_owned(),
            note: "Spring semester computer science course".to_owned(),
            ends_at: Some((now + days(180)).as_millisecond()),
            max_users: Limit::Max(30),
            max_connections: Limit::Max(20),
            max_providers: Limit::Max(2),
            public_only: true,
        };
        let id = create_tenant(&shared.config, t, (at, by), SCHOOL.slug, &terms)?;
        for provider in providers::list(t)? {
            for (slug, terms) in &demo.assignments {
                assignments::put(t, at, by, (slug, provider.id), terms)?;
            }
        }
        store::tenants::get(t, id)
    };
    let school = service.db.write(add_school).await?;
    tenants.open(&school).await?;
    service.reload().await?;

    let [everyday, admin] = live(tenants, ORGANIZATION.slug, demo.company, (server, now)).await?;
    live(tenants, SCHOOL.slug, demo.school, (server, now)).await?;
    let school = tenants.get(SCHOOL.slug).context("the school is a tenant")?;
    let add_seats = move |t: &Transaction<'_>| {
        let groups = groups::list(t)?.into_iter();
        let seats = NewSeats {
            seats: 20,
            expires_at: (now + days(30)).as_millisecond(),
            access_ends_at: Some((now + days(180)).as_millisecond()),
            group_ids: groups
                .filter(|group| group.name == "Course")
                .map(|group| group.id)
                .collect(),
        };
        seats::create(t, now, Actor::default(), &seats)
    };
    school.state.db.write(add_seats).await?;
    Ok([everyday, admin, service_login])
}

/// Sets the organization up and stores what its people have done until `now`. Returns the logins of
/// the second one's everyday key and the first one's admin key.
async fn live(
    tenants: &Tenants,
    slug: &str,
    company: Company,
    (server, now): (SocketAddr, Timestamp),
) -> anyhow::Result<[Login; 2]> {
    let tenant = tenants.get(slug).context("the organization is a tenant")?;
    let state = &tenant.state;
    let everyday = company.people.iter().map(|person| (person, false));
    let admin = company.people.first().map(|person| (person, true));
    let mut keys = Vec::with_capacity(company.people.len() + 1);
    for (person, is_admin) in everyday.chain(admin) {
        keys.push((*person, Arc::new(crypto::generate_key()?), is_admin));
    }
    let logins = [1, keys.len() - 1].map(|index| {
        let (person, key, is_admin) = &keys[index];
        Login {
            username: person.username,
            key: Arc::clone(key),
            is_admin: *is_admin,
        }
    });
    let people = found(state, company, keys, (server, now - days(120))).await?;

    // Always the same numbers, so that two screenshots differ only by the date.
    let mut rng = StdRng::seed_from_u64(20);
    let shifts = past::shifts(&mut rng, now, &people)?;
    let catalog = &state.live.load().catalog;
    let used = past::usage(&mut rng, now, &shifts, (state.realm, catalog))?;
    for completion in &used {
        state.shared.ledger.add(completion);
    }
    let logins_at: Vec<_> = shifts.iter().map(|s| (s.who.key_id, s.from)).collect();
    let write = move |t: &Transaction<'_>| {
        for (key_id, at) in logins_at {
            keys::set_last_used(t, key_id, at)?; // the last one stays
        }
        Ok::<_, ApiError>(usage::insert(t, &used)?)
    };
    state.db.write(write).await?;
    Ok(logins)
}

/// Stores the company, puts it into force and looks for the models of its endpoints. Returns its
/// people.
async fn found(
    state: &AppState,
    company: Company,
    keys: Vec<(Person, Arc<PrivateKey>, bool)>,
    (server, at): (SocketAddr, Timestamp),
) -> anyhow::Result<Vec<Who>> {
    let cipher = state.cipher.clone();
    let found = move |t: &Transaction<'_>| {
        let people = add_people(t, at, &keys)?;
        let by = people
            .last()
            .map_or_else(Actor::default, |admin| admin.actor(at));
        let mut ids = HashMap::default();
        for provider in mirror::list(t)? {
            let models = provider.models.into_iter();
            ids.extend(models.map(|model| (("model", model.public_name), model.id)));
            ids.insert(("provider", provider.name), provider.id);
        }
        Founding { t, at, by, ids }.add(&company, &people, server, &cipher)?;
        Ok::<_, ApiError>(people)
    };
    let people = state.db.write(found).await?;
    state.reload().await?;
    for provider in state.db.read(providers::list).await? {
        for endpoint in provider.endpoints {
            let found = discovery::discover(state, endpoint.id).await?;
            let store = move |t: &Transaction<'_>| found.store(t, at, endpoint.id);
            state.db.write(store).await?;
        }
    }
    Ok(people)
}

/// Stores a service admin and returns the login.
async fn service_admin(state: &AppState, at: Timestamp) -> anyhow::Result<Login> {
    let username = "anna.berger";
    let key = Arc::new(crypto::generate_key()?);
    let public_key = key.public_key().clone();
    let add = move |t: &Transaction<'_>| {
        let by = Actor::default();
        let user_id = users::create(t, at, by, (username, "Anna Berger", None), None)?;
        let key = NewKey {
            name: "laptop",
            public_key: &public_key,
            is_admin: true,
        };
        keys::add(t, at, by, user_id, &key)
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
    ids: HashMap<(&'static str, String), i64>,
}

impl Founding<'_> {
    fn id(&self, kind: &'static str, name: &'static str) -> Result<i64, ApiError> {
        let id = self.ids.get(&(kind, name.to_owned())).copied();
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
                .map(|who| (("user", who.username.to_owned()), who.user_id)),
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
            self.ids.insert(
                ("group", (*name).to_owned()),
                groups::create(t, at, by, &group)?,
            );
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
        if let Entry::Vacant(entry) = self.ids.entry(("provider", provider.to_owned())) {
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
        self.ids.insert(("endpoint", name.to_owned()), id);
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
        self.ids.insert(("model", model.name.to_owned()), model_id);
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
