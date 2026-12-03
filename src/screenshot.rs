use chrono::Local;
use gtk::glib;
use std::fs::{self, File};
use std::process::{Command, Stdio};

pub(crate) fn capture() -> Result<(), String> {
    let missing: Vec<_> = ["slurp", "grim", "wl-copy"]
        .into_iter()
        .filter(|tool| glib::find_program_in_path(tool).is_none())
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "Install {} to take a region screenshot.",
            missing.join(", ")
        ));
    }

    let selection = Command::new("slurp")
        .output()
        .map_err(|error| error.to_string())?;
    if !selection.status.success() {
        let detail = String::from_utf8_lossy(&selection.stderr);
        if selection.status.code() == Some(1) && matches!(detail.trim(), "" | "selection cancelled")
        {
            return Ok(());
        }
        return Err(format!("Could not select a region. {}", detail.trim()));
    }
    let region = std::str::from_utf8(&selection.stdout)
        .map_err(|error| error.to_string())?
        .trim();
    if region.is_empty() {
        return Ok(());
    }

    let directory =
        glib::user_special_dir(glib::UserDirectory::Pictures).unwrap_or_else(glib::home_dir);
    fs::create_dir_all(&directory).map_err(|error| format!("{}: {error}", directory.display()))?;
    let path = directory.join(format!(
        "Screenshot-{}-{}.png",
        Local::now().format("%Y-%m-%d_%H-%M-%S"),
        glib::uuid_string_random()
    ));
    let file = File::create_new(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let result = Command::new("grim")
        .args(["-g", region, "-t", "png", "-"])
        .stdout(Stdio::from(file))
        .output();
    match result {
        Ok(output) if output.status.success() => {}
        result => {
            let _ = fs::remove_file(&path);
            let detail = match result {
                Ok(output) => String::from_utf8_lossy(&output.stderr).trim().to_owned(),
                Err(error) => error.to_string(),
            };
            return Err(format!("Could not capture the region. {detail}"));
        }
    }

    let copy = || -> std::io::Result<_> {
        Command::new("wl-copy")
            .args(["--type", "image/png"])
            .stdin(Stdio::from(File::open(&path)?))
            .stdout(Stdio::null())
            .status()
    };
    println!("{}", path.display());
    match copy() {
        Ok(status) if status.success() => Ok(()),
        result => Err(format!(
            "Screenshot saved to {}. Could not copy it to the clipboard ({result:?}).",
            path.display()
        )),
    }
}

pub(crate) fn run() -> glib::ExitCode {
    match capture() {
        Ok(()) => glib::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("[screenshot] {error}");
            glib::ExitCode::FAILURE
        }
    }
}
