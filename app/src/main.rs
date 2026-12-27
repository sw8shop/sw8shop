// No console window of its own on Windows.
#![windows_subsystem = "windows"]

use anyhow::Context;

fn main() -> anyhow::Result<()> {
    let home = sw8_protocol::Home::from_env().context("set SW8SHOP_HOME or HOME")?;
    sw8_app::run(sw8_protocol::Home(std::path::absolute(home.0)?), sw8_app::cli(), |_| {})
}
