//! Functional, non-object-oriented Godot binding skeleton for Cremona.
//!
//! Public APIs are free functions over plain data and opaque handles.
//! No classes, inheritance, methods, or virtual dispatch are used.

pub mod types;
pub mod functional;
pub mod parity;
pub mod libraries;

pub use types::*;
pub use functional::*;
pub use parity::*;
pub use libraries::*;
