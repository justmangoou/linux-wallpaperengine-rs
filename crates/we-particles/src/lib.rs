//! CPU particle simulation for Wallpaper Engine particle systems (`particles/*.json`).
//!
//! The crate is GPU-free: [`parse`] reads a particle definition, [`System`] simulates it and exposes
//! the live [`Particle`] array which a renderer turns into sprite/rope/trail geometry.
//!
//! Coordinates: the system works in the particle object's local, y-up, scene-centred space (the
//! same space the renderer's model matrix starts from). JSON values are authored y-down, so the
//! y component of positions/velocities/gravity is negated where they enter the simulation.

mod def;
mod perlin;
pub use perlin::set_fast_noise;
mod sim;

pub use def::*;
pub use sim::*;
