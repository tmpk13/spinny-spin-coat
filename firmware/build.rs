//! Links the esp-hal scripts and bakes the settings into the firmware.
//!
//! Settings come from `spin-config.toml` at the repository root, or the
//! file named by the `SPIN_CONFIG` environment variable. Two overrides:
//! - `SPIN_DEFAULT_TIME` (e.g. `3:00`) replaces `[time] default_run`,
//! - the `pot-reversed` cargo feature forces `pot_reversed = true`.
//!
//! The result is written to `$OUT_DIR/config.rs` as `pub const CONFIG`.

use std::{env, fs, path::PathBuf};

use spin_logic::{parse_duration_ms, Config};

fn main() {
    // linkall.x pulls in the esp-hal and bootloader linker scripts.
    // It must be the last linker argument.
    println!("cargo:rustc-link-arg=-Tlinkall.x");

    if let Err(e) = write_config() {
        // A failing build script shows its stderr; name the cause plainly.
        eprintln!("spin coater settings: {e}");
        std::process::exit(1);
    }
}

fn write_config() -> Result<(), String> {
    println!("cargo:rerun-if-env-changed=SPIN_CONFIG");
    println!("cargo:rerun-if-env-changed=SPIN_DEFAULT_TIME");
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let path = match env::var("SPIN_CONFIG") {
        Ok(p) if !p.is_empty() => PathBuf::from(p),
        _ => manifest.join("../spin-config.toml"),
    };
    println!("cargo:rerun-if-changed={}", path.display());
    let text = fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let mut cfg = Config::from_toml(&text).map_err(|e| format!("{}: {e}", path.display()))?;

    if env::var_os("CARGO_FEATURE_POT_REVERSED").is_some() {
        cfg.pot_reversed = true;
    }
    if let Ok(t) = env::var("SPIN_DEFAULT_TIME") {
        if !t.is_empty() {
            cfg.default_run_ms = parse_duration_ms(&t)
                .ok_or_else(|| format!("--default-time {t:?}: use seconds or m:ss, e.g. 3:00"))?;
        }
    }
    cfg.validate()
        .map_err(|e| format!("{}: {e}", path.display()))?;

    // `Config`'s Debug output is a valid struct literal (plain integer and
    // bool fields only).
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("config.rs");
    let code = format!("/// Settings from spin-config.toml, fixed at build time.\npub const CONFIG: Config = {cfg:?};\n");
    fs::write(&out, code).map_err(|e| format!("writing {}: {e}", out.display()))
}
