//! Standalone comparison build, independent of the gateway binary and Cargo.
extern crate self as hk_reservation;

#[path = "../../src/policy.rs"]
mod gateway;
mod privacy {
    include!(env!("HK_PRIVACY_SOURCE"));
}
pub use gateway::*;
pub use privacy::*;

#[path = "src/decide.rt"]
mod decide;

use std::io::{self, Read, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    loop {
        let mut frame = [0u8; 64];
        let mut used = 0;
        while used < frame.len() {
            match input.read(&mut frame[used..]) {
                Ok(0) if used == 0 => return ExitCode::SUCCESS,
                Ok(0) => return ExitCode::from(2),
                Ok(n) => used += n,
                Err(_) => return ExitCode::FAILURE,
            }
        }
        let Some(answer) = decide::decide(&frame) else {
            return ExitCode::from(2);
        };
        if output.write_all(&answer).is_err() {
            return ExitCode::FAILURE;
        }
    }
}
