use std::io::Write as _;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use gigabyte_monitor_control::ddc::VcpReply;
use gigabyte_monitor_control::features::{self, Access, Code, E0_NEVER_TOUCH, FEATURES, Feature, Safety};
use gigabyte_monitor_control::dashboard::Stat;
use gigabyte_monitor_control::{Monitor, ddc};

/// Control Gigabyte monitors over USB (DDC/CI through the monitor's hub).
#[derive(Parser)]
#[command(name = "gigactl", version, about)]
struct Cli {
    /// Device path from `gigactl devices` (default: the first one found).
    #[arg(long, global = true)]
    device: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List connected bridge devices.
    Devices,
    /// Show model, firmware and bridge.
    Info,
    /// List the settings this tool knows by name.
    Features,
    /// Read settings by name (default: every readable one).
    Get { names: Vec<String> },
    /// Change a setting. Values are names (see `features`) or numbers.
    Set {
        name: String,
        value: String,
        /// Required for settings that blank the screen or move the USB hub away (input, kvm).
        #[arg(long)]
        yes: bool,
    },
    /// Print the DDC/CI capabilities string.
    Caps,
    /// Read every Gigabyte E0 sub-command and report which ones the firmware handles (read-only).
    Scan {
        /// Also write the results as CSV.
        #[arg(long)]
        csv: Option<std::path::PathBuf>,
    },
    /// The OSD Dashboard: `items` lists which stats it shows; `push <stat> <value|na>` sends one
    /// figure. Turn the overlay itself on with `set dashboard on`.
    Dashboard {
        #[command(subcommand)]
        action: DashAction,
    },
    /// Debugging: send a get for a VCP code (or `e0 <sub>`) and print the raw reply bytes.
    Raw {
        /// `vcp` or `e0`.
        kind: String,
        /// Code or sub-command, hex.
        code: String,
        /// Bytes to read.
        #[arg(long, default_value_t = 12)]
        len: usize,
    },
}

#[derive(Subcommand)]
enum DashAction {
    /// Show which stats the overlay displays.
    Items,
    /// Show or hide one stat on the overlay.
    Show { stat: String, on: String },
    /// Push one figure; `na` shows it as unavailable.
    Push { stat: String, value: String },
}

fn stat_by_name(s: &str) -> Result<Stat> {
    let key = |x: &str| x.to_ascii_lowercase().replace([' ', '-', '_'], "");
    Stat::ALL
        .into_iter()
        .find(|st| key(st.label()) == key(s) || key(&st.label().replace("temperature", "temp")) == key(s))
        .with_context(|| {
            let names: Vec<String> = Stat::ALL.iter().map(|s| s.label().to_lowercase().replace(' ', "-")).collect();
            format!("unknown stat '{s}'; one of: {}", names.join(", "))
        })
}

fn dashboard(m: &mut Monitor, action: DashAction) -> Result<()> {
    match action {
        DashAction::Items => {
            for st in Stat::ALL {
                let shown = match m.get_e0(st.visibility_sub())? {
                    Some(v) if v.current != 0 => "shown",
                    Some(_) => "hidden",
                    None => "not supported",
                };
                println!("{:<16} {shown}", st.label());
            }
        }
        DashAction::Show { stat, on } => {
            let st = stat_by_name(&stat)?;
            let v = match on.as_str() {
                "on" | "1" | "yes" => 1,
                "off" | "0" | "no" => 0,
                _ => bail!("expected on or off"),
            };
            let r = m.set_e0_verified(st.visibility_sub(), v)?;
            println!("{}: {}", st.label(), if r.current != 0 { "shown" } else { "hidden" });
        }
        DashAction::Push { stat, value } => {
            let st = stat_by_name(&stat)?;
            let v = match value.as_str() {
                "na" => None,
                n => Some(n.parse::<i32>().context("value must be a number or na")?),
            };
            m.push_dashboard(st, v)?;
            match v {
                Some(v) => println!("{}: pushed {v} {}", st.label(), st.unit()),
                None => println!("{}: pushed unavailable", st.label()),
            }
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Devices => devices(),
        Command::Info => info(&mut open(&cli.device)?),
        Command::Features => {
            list_features();
            Ok(())
        }
        Command::Get { names } => get(&mut open(&cli.device)?, &names),
        Command::Set { name, value, yes } => set(&mut open(&cli.device)?, &name, &value, yes),
        Command::Caps => {
            println!("{}", open(&cli.device)?.capabilities()?);
            Ok(())
        }
        Command::Scan { csv } => scan(&mut open(&cli.device)?, csv.as_deref()),
        Command::Dashboard { action } => dashboard(&mut open(&cli.device)?, action),
        Command::Raw { kind, code, len } => raw(&mut open(&cli.device)?, &kind, &code, len),
    }
}

fn open(device: &Option<String>) -> Result<Monitor> {
    Ok(Monitor::open_default(device.as_deref())?)
}

fn devices() -> Result<()> {
    let all = Monitor::find_all()?;
    if all.is_empty() {
        println!("{}", gigabyte_monitor_control::Error::NoDevice);
    }
    for d in all {
        println!("{}  {:04x}:{:04x}", d.path, d.vid, d.pid);
    }
    Ok(())
}

fn info(m: &mut Monitor) -> Result<()> {
    let d = m.device().clone();
    println!("device    {}  ({:04x}:{:04x}, {:?})", d.path, d.vid, d.pid, m.bridge());
    println!("model     {}", m.model()?);
    println!("firmware  F{:02}", m.firmware()?);
    Ok(())
}

fn list_features() {
    println!("{:<20} {:<7} {:<5} {:<12} description / values", "name", "code", "rw", "safety");
    for f in FEATURES {
        let rw = if f.access == Access::ReadOnly { "r" } else { "rw" };
        let values = if f.values.is_empty() {
            String::new()
        } else {
            let v: Vec<String> = f.values.iter().map(|(n, s)| format!("{n}={s}")).collect();
            format!("  [{}]", v.join(" "))
        };
        println!("{:<20} {:<7} {:<5} {:<12} {}{}", f.name, f.code_label(), rw, format!("{:?}", f.safety), f.description, values);
    }
}

fn read(m: &mut Monitor, f: &Feature) -> Result<Option<VcpReply>> {
    Ok(match f.code {
        Code::Vcp(c) => Some(m.get_vcp(c)?),
        Code::E0(s) => m.get_e0(s)?,
    })
}

fn show(f: &Feature, v: Option<VcpReply>) {
    match v {
        Some(v) => {
            let name = f.value_name(v.current).map(|n| format!(" ({n})")).unwrap_or_default();
            println!("{:<20} {}{}   max {}", f.name, v.current, name, v.max);
        }
        None => println!("{:<20} not supported by this monitor", f.name),
    }
}

fn get(m: &mut Monitor, names: &[String]) -> Result<()> {
    let list: Vec<&Feature> = if names.is_empty() {
        FEATURES.iter().collect()
    } else {
        names
            .iter()
            .map(|n| features::find(n).with_context(|| format!("unknown setting '{n}' (see `gigactl features`)")))
            .collect::<Result<_>>()?
    };
    for f in list {
        match read(m, f) {
            Ok(v) => show(f, v),
            Err(e) => println!("{:<20} error: {e}", f.name),
        }
    }
    Ok(())
}

fn hdr_on(m: &mut Monitor) -> bool {
    features::find("hdr").and_then(|f| read(m, f).ok().flatten()).is_some_and(|r| r.current == 1)
}

fn set(m: &mut Monitor, name: &str, value: &str, yes: bool) -> Result<()> {
    let f = features::find(name).with_context(|| format!("unknown setting '{name}' (see `gigactl features`)"))?;
    if f.access == Access::ReadOnly {
        bail!("{} is read-only", f.name);
    }
    let v = f.parse_value(value).with_context(|| format!("'{value}' is not a value of {}", f.name))?;
    let current = read(m, f)?.with_context(|| format!("{} is not supported by this monitor", f.name))?;
    if v > current.max {
        bail!("{v} is above the maximum the monitor reports for {} ({})", f.name, current.max);
    }
    if v == current.current {
        println!("{} is already {v}", f.name);
        return Ok(());
    }
    match f.safety {
        Safety::Safe => {}
        Safety::Disruptive if !yes => bail!("{}: {}. Re-run with --yes to proceed", f.name, f.description),
        Safety::ControlLoss if !yes => bail!(
            "{}: this moves the monitor's USB hub (keyboard, mouse and this control channel) to the \
             other computer, and this computer cannot switch it back; use the monitor's KVM button. \
             Re-run with --yes to proceed",
            f.name
        ),
        _ => {}
    }
    match (f.code, f.safety) {
        (Code::E0(s), Safety::ControlLoss) => {
            m.set_e0(s, v as u8)?;
            println!("{}: sent {v}. Not verified: the control channel has moved to the other upstream port", f.name);
        }
        (Code::E0(s), _) => {
            let r = m.set_e0_verified(s, v as u8)?;
            show(f, Some(r));
        }
        (Code::Vcp(c), _) => {
            let r = m.set_vcp_verified(c, v)?;
            show(f, Some(r));
        }
    }
    if features::locked_by_hdr(f.name) && hdr_on(m) {
        eprintln!(
            "note: the monitor is in HDR mode, where its menu locks {}; it stored the value, but you \
             may not see a change until HDR is off (Windows Settings, System, Display)",
            f.name
        );
    }
    Ok(())
}

fn scan(m: &mut Monitor, csv: Option<&std::path::Path>) -> Result<()> {
    let mut rows = Vec::new();
    for sub in 0u8..=0xFF {
        if E0_NEVER_TOUCH.contains(&sub) {
            rows.push((sub, "skipped".to_string(), None));
            continue;
        }
        let row = match m.transact_raw(&ddc::get_e0(sub), 12) {
            Ok(buf) => match ddc::parse_reply(&buf, m.bridge().reply_prefix()) {
                Ok(ddc::Reply::Vcp(v)) if v.e0_handled() => ("handled".into(), Some(v)),
                Ok(ddc::Reply::Vcp(_)) => ("not handled".into(), None),
                Ok(other) => (format!("unexpected {other:?}"), None),
                Err(e) => (format!("unparsed ({e})"), None),
            },
            Err(e) => (format!("error ({e})"), None),
        };
        let name = FEATURES.iter().find(|f| f.code == Code::E0(sub)).map(|f| f.name).unwrap_or("");
        match &row.1 {
            Some(v) => println!("E0 {sub:02X}  handled      max {:<5} current {:<5} {name}", v.max, v.current),
            None if row.0 != "not handled" => println!("E0 {sub:02X}  {}", row.0),
            None => {}
        }
        rows.push((sub, row.0, row.1));
    }
    let handled = rows.iter().filter(|r| r.2.is_some()).count();
    println!("{handled} handled, {} not handled, {} skipped", rows.iter().filter(|r| r.1 == "not handled").count(), E0_NEVER_TOUCH.len());
    if let Some(path) = csv {
        let mut w = std::fs::File::create(path)?;
        writeln!(w, "sub,status,max,current")?;
        for (sub, status, v) in rows {
            let (mx, cur) = v.map(|v| (v.max.to_string(), v.current.to_string())).unwrap_or_default();
            writeln!(w, "{sub:02X},{status},{mx},{cur}")?;
        }
    }
    Ok(())
}

fn raw(m: &mut Monitor, kind: &str, code: &str, len: usize) -> Result<()> {
    let c = u8::from_str_radix(code.trim_start_matches("0x"), 16).context("code must be hex")?;
    let frame = match kind {
        "vcp" => ddc::get_vcp(c),
        "e0" => {
            if E0_NEVER_TOUCH.contains(&c) {
                bail!("E0 {c:02X} is on the never-touch list");
            }
            ddc::get_e0(c)
        }
        _ => bail!("kind must be vcp or e0"),
    };
    let buf = m.transact_raw(&frame, len)?;
    let hex: Vec<String> = buf.iter().map(|b| format!("{b:02X}")).collect();
    println!("sent {}", frame.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" "));
    println!("got  {} ({} bytes)", hex.join(" "), buf.len());
    Ok(())
}
