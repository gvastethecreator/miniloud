//! `cargo xtask bundle`: builds the plugin in release mode and lays it out for hosts:
//! - target/bundled/MiniLoud.vst3/Contents/x86_64-win/MiniLoud.vst3 (VST3 bundle)
//! - target/bundled/MiniLoud.clap
//! - target/bundled/miniloud_vdj.dll (native VirtualDJ effect)
//! - target/bundled/MINILOUD.exe (standalone app)
//! - target/bundled/miniloud-cli.exe (command line, for scripts and agents)
//!
//! `cargo xtask release`: bundles, then packs one zip per format into target/release-assets, the
//! files a GitHub release carries. Each zip holds the format, the license, the notices and a short
//! INSTALL.txt with the folder it goes in, and compiles the installer (installer/miniloud.iss).

use std::path::Path;
use std::process::{exit, Command};
use std::{env, fs};

/// Release assets: zip name, what goes in it (from target/bundled), and where it is installed.
const ASSETS: [(&str, &[&str], &str); 5] = [
    ("MINILOUD-VST3", &["MiniLoud.vst3"], "Copy MiniLoud.vst3 to C:\\Program Files\\Common Files\\VST3\\ and rescan plugins in your host."),
    ("MINILOUD-CLAP", &["MiniLoud.clap"], "Copy MiniLoud.clap to C:\\Program Files\\Common Files\\CLAP\\ and rescan plugins in your host."),
    ("MINILOUD-VirtualDJ", &["miniloud_vdj.dll"], "Copy miniloud_vdj.dll to Documents\\VirtualDJ\\Plugins64\\SoundEffect\\ and restart VirtualDJ."),
    ("MINILOUD-App", &["MINILOUD.exe"], "Run MINILOUD.exe from any folder."),
    ("miniloud-cli", &["miniloud-cli.exe", "skills"], "Put miniloud-cli.exe in a folder on your PATH. skills/miniloud/SKILL.md teaches AI agents to use it."),
];

fn main() {
    match env::args().nth(1).as_deref() {
        Some("bundle") => bundle(),
        Some("release") => {
            bundle();
            release();
        }
        _ => {
            eprintln!("usage: cargo xtask bundle | release");
            exit(2);
        }
    }
}

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("workspace root")
}

fn bundle() {
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let status = Command::new(cargo).args(["build", "--release", "-p", "miniloud", "-p", "miniloud-vdj", "-p", "miniloud-standalone", "-p", "miniloud-cli"]).status().expect("run cargo");
    if !status.success() {
        exit(status.code().unwrap_or(1));
    }
    let release = root().join("target/release");
    let out = root().join("target/bundled");
    let plugin = release.join("miniloud.dll");

    let vst3 = out.join("MiniLoud.vst3/Contents/x86_64-win");
    fs::create_dir_all(&vst3).expect("create bundle folders");
    copy(&plugin, &vst3.join("MiniLoud.vst3"));
    copy(&plugin, &out.join("MiniLoud.clap"));
    copy(&release.join("miniloud_vdj.dll"), &out.join("miniloud_vdj.dll"));
    copy(&release.join("miniloud-standalone.exe"), &out.join("MINILOUD.exe"));
    copy(&release.join("miniloud-cli.exe"), &out.join("miniloud-cli.exe"));
    copy_dir(&root().join("skills/miniloud"), &out.join("skills/miniloud"));
}

fn release() {
    let bundled = root().join("target/bundled");
    let out = root().join("target/release-assets");
    let _ = fs::remove_dir_all(&out);
    for (name, items, install) in ASSETS {
        let stage = out.join("stage").join(name);
        fs::create_dir_all(&stage).expect("create stage folder");
        for item in items {
            let from = bundled.join(item);
            if from.is_dir() {
                copy_dir(&from, &stage.join(item));
            } else {
                copy(&from, &stage.join(item));
            }
        }
        copy(&root().join("LICENSE.md"), &stage.join("LICENSE.md"));
        copy(&root().join("NOTICE.md"), &stage.join("NOTICE.md"));
        fs::write(stage.join("INSTALL.txt"), format!("{install}\r\n")).expect("write INSTALL.txt");
        // Windows 10 and 11 ship bsdtar, which writes zip archives (a GNU tar on PATH does not).
        let zip = out.join(format!("{name}.zip"));
        let tar = Path::new(&env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())).join("System32\\tar.exe");
        let status = Command::new(tar).arg("-a").arg("-c").arg("-f").arg(&zip).arg("-C").arg(&stage).arg(".").status().expect("run tar");
        if !status.success() {
            eprintln!("tar failed for {name}");
            exit(1);
        }
        println!("{}", zip.display());
    }
    let _ = fs::remove_dir_all(out.join("stage"));
    installer();
}

/// Compiles installer/miniloud.iss into target/release-assets/MINILOUD-Setup-x64.exe with Inno Setup 6
/// (`ISCC` names the compiler when it is not in one of its default folders).
fn installer() {
    let local = env::var("LOCALAPPDATA").map(|d| Path::new(&d).join("Programs\\Inno Setup 6\\ISCC.exe")).ok();
    let found = env::var("ISCC")
        .ok()
        .map(Into::into)
        .into_iter()
        .chain(local)
        .chain([Path::new("C:\\Program Files (x86)\\Inno Setup 6\\ISCC.exe").to_path_buf()])
        .find(|p: &std::path::PathBuf| p.is_file());
    let Some(iscc) = found else {
        eprintln!("Inno Setup 6 not found: install it (winget install JRSoftware.InnoSetup) or set ISCC");
        exit(1);
    };
    let manifest = fs::read_to_string(root().join("crates/standalone/Cargo.toml")).expect("read app manifest");
    let version = manifest.lines().find_map(|l| l.strip_prefix("version = \"")?.strip_suffix('"')).expect("app version");
    let status = Command::new(iscc).arg("/Q").arg(format!("/DVersion={version}")).arg(root().join("installer/miniloud.iss")).status().expect("run ISCC");
    if !status.success() {
        exit(status.code().unwrap_or(1));
    }
    println!("{}", root().join("target/release-assets/MINILOUD-Setup-x64.exe").display());
}

fn copy(from: &Path, to: &Path) {
    if let Err(e) = fs::copy(from, to) {
        eprintln!("copy {} -> {}: {e}", from.display(), to.display());
        exit(1);
    }
    println!("{}", to.display());
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create folder");
    for entry in fs::read_dir(from).expect("read folder").flatten() {
        let path = entry.path();
        if path.is_dir() {
            copy_dir(&path, &to.join(entry.file_name()));
        } else {
            copy(&path, &to.join(entry.file_name()));
        }
    }
}
