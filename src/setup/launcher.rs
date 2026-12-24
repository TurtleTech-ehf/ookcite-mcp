//! Select a client installer without invoking a shell or a system locator.

use std::path::{Path, PathBuf};
use std::process::Command;

fn search_path() -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|value| {
            std::env::split_paths(&value)
                .filter(|p| p.is_absolute())
                .collect()
        })
        .unwrap_or_default()
}

fn executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    meta.is_file()
}

fn installed_binary(paths: &[PathBuf], windows: bool) -> Option<String> {
    let name = if windows {
        "ookcite-mcp.exe"
    } else {
        "ookcite-mcp"
    };
    paths
        .iter()
        .map(|dir| dir.join(name))
        .filter(|file| file.is_absolute() && executable(file))
        .find_map(|file| file.into_os_string().into_string().ok())
}

pub(super) fn find_binary() -> Option<String> {
    installed_binary(&search_path(), cfg!(windows))
        // add-mcp splits a command string into words. Prefer the package if
        // that would change which executable the client starts.
        .filter(|file| !file.contains(char::is_whitespace) && !file.contains(['"', '\'']))
}

pub(super) fn npx() -> std::io::Result<Command> {
    installer(&search_path(), cfg!(windows)).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Install Node.js with npm and put npx on PATH",
        )
    })
}

// Windows npm installs npx.cmd. Follow the shim's Node entry point directly
// so paths and client settings never pass through the command interpreter.
fn installer(paths: &[PathBuf], windows: bool) -> Option<Command> {
    let dirs = || paths.iter().filter(|dir| dir.is_absolute());
    let program = if windows { "npx.exe" } else { "npx" };
    for dir in dirs() {
        let binary = dir.join(program);
        if executable(&binary) {
            return Some(Command::new(binary));
        }
        if !windows || !dir.join("npx.cmd").is_file() {
            continue;
        }
        let node = std::iter::once(dir)
            .chain(dirs())
            .map(|p| p.join("node.exe"))
            .find(|p| executable(p))?;
        let npm = dir.join("node_modules/npm/bin");
        let shim = npm.join("npm-shim.js");
        let legacy = npm.join("npx-cli.js");
        let mut cmd = Command::new(node);
        if shim.is_file() {
            cmd.arg(shim).arg("npx");
        } else if legacy.is_file() {
            cmd.arg(legacy);
        } else {
            return None;
        }
        return Some(cmd);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn make_executable(path: &Path) {
        fs::write(path, b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }

    #[test]
    fn windows_installer_uses_node_and_passes_client_values_verbatim() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("node install");
        let npm = dir.join("node_modules/npm/bin");
        fs::create_dir_all(&npm).unwrap();
        fs::write(dir.join("npx.cmd"), b"").unwrap();
        let node = dir.join("node.exe");
        make_executable(&node);
        let path = [dir.clone()];
        assert!(installer(&path, true).is_none());
        fs::write(npm.join("npx-cli.js"), b"").unwrap();
        let old = installer(&path, true).unwrap();
        assert_eq!(old.get_program(), node.as_os_str());
        assert_eq!(
            old.get_args().next(),
            Some(npm.join("npx-cli.js").as_os_str())
        );
        fs::write(npm.join("npm-shim.js"), b"").unwrap();
        let mut cmd = installer(&path, true).unwrap();
        let value = "LOOKUP=a & b %name%";
        cmd.args(["--env", value]);
        assert_eq!(cmd.get_program(), node.as_os_str());
        let mut args = cmd.get_args();
        assert_eq!(args.next(), Some(npm.join("npm-shim.js").as_os_str()));
        assert_eq!(args.collect::<Vec<_>>(), ["npx", "--env", value]);
    }

    #[test]
    fn installed_client_uses_the_native_extension_without_a_locator() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("ookcite-mcp.exe");
        make_executable(&binary);
        let paths = [PathBuf::from("."), dir.path().to_owned()];
        assert_eq!(installed_binary(&paths, false), None);
        assert_eq!(installed_binary(&paths, true).as_deref(), binary.to_str());
    }
}
