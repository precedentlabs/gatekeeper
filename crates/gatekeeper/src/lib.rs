//! `GateKeeper`: an LLM gateway reached only through a post-quantum SSH tunnel. This crate is the SSH
//! server, the HTTP routes, the proxy, the database and the command line.

pub mod api;
pub mod attempts;
pub mod audit;
pub mod catalog;
pub mod cli;
pub mod config;
pub mod conns;
pub mod db;
pub mod discovery;
pub mod end_date;
pub mod error;
pub mod export;
pub mod files;
pub mod filter;
pub mod guard;
pub mod hours;
pub mod join;
pub mod ledger;
pub mod own_task;
pub mod prices;
pub mod proxy;
pub mod public_ip;
pub mod realm;
pub mod retention;
pub mod router;
pub mod seal;
pub mod server;
pub mod skill;
pub mod snapshot;
pub mod ssh;
pub mod state;
pub mod store;
pub mod tenants;
pub mod web;
