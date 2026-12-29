//! The screens, drawn from values passed in; no hardware and no global state.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod ai;
mod civil;
mod clock;
pub mod cover;
pub mod diag;
pub mod gif;
pub mod layout;
mod media;
pub mod palette;
mod parts;
pub mod pc;
mod printf;
pub mod screens;
pub mod textimg;
pub mod views;
pub mod vis;
mod warnings;
mod weather;

pub use civil::{Civil, Clock};
pub use screens::{Face, Faces, Going, Scene};
pub use views::View;
pub use warnings::PcWarn;
pub use weather::{Cyclone, Day, Icon, Rain, Weather};

pub const W: i32 = settings::TFT_W;
pub const H: i32 = settings::TFT_H;
pub const PANELS: usize = 3;

pub trait Stats {
    fn num(&self, key: &str) -> f64;

    fn text(&self, _key: &str) -> &str {
        ""
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Warn {
    #[default]
    None,
    High,
    Critical,
}
