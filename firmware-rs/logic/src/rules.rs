//! All the rules that act on the PC and the board, in one state.

use crate::{Actions, Inputs, Light, Saved, going::Notice, night::Night, optos::Optos, power::Power, presence::Presence};

pub struct Rules {
    pub light: Light,
    pub(crate) night: Night,
    pub(crate) presence: Presence,
    pub(crate) power: Power,
    pub(crate) going: Notice,
    pub(crate) optos: Optos,
    pub(crate) next_id: u32,
}

const FIRST_ID: u32 = 0x10_0000;

impl Rules {
    pub fn load(saved: &mut dyn Saved, random: u32) -> Self {
        Self {
            light: Light::load(saved),
            night: Night::load(saved),
            presence: Presence::load(saved),
            power: Power::load(saved),
            going: Notice::default(),
            optos: Optos::default(),
            next_id: FIRST_ID + (random & 0xffff),
        }
    }

    pub fn poll(&mut self, i: &Inputs, out: &mut Actions) {
        self.poll_power(i, out);
        self.poll_night(i, out);
        self.poll_presence(i, out);
        self.poll_going(i, out);
        self.light.poll(i.clock.ms, out);
    }
}
