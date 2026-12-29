//! The values of settings.h as constants; feature `own` reads the real file, else settings_example.h.

#![no_std]
#![allow(unused_parens)]

include!(concat!(env!("OUT_DIR"), "/settings.rs"));
