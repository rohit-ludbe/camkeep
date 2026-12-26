// Without this, Windows opens a black window next to the app.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod auto;
mod cameras;
mod config;
mod engine;
mod kp2p;
mod live;
mod look;
mod media;
mod merge;
mod os;
mod relay;
mod sdcard;
mod sync;
mod ts;

#[cfg(test)]
mod live_tests;

fn main() {
    app::run();
}
