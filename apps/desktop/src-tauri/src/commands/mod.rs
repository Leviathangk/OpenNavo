pub mod app;
pub mod catalog;
pub mod deeplink;
pub mod env;
pub mod firewall;
pub mod library;
pub mod maintenance;
pub mod mcp;
pub mod mirror;
pub mod permissions;
pub mod security;
pub mod settings;
pub mod system;
pub mod tasks;
pub mod updates;

pub mod webapps;

pub mod uninstall;

pub mod cleanup;

pub mod monitor;

pub mod appstore;

pub mod iphone;

#[cfg(test)]
mod ipc_responsiveness_tests;
