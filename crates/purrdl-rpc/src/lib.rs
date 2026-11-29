//! Aria2 JSON-RPC 2.0 compatible server for PurrDL.

pub mod auth;
pub mod mapper;
pub mod methods;
pub mod protocol;
pub mod server;

pub use server::RpcServerHandle;
