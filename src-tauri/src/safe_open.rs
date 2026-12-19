//! The desktop shell can execute a file instead of displaying its contents.
//! Guard generic Open; revealing the containing folder does not launch it.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

const BLOCKED: &str = "The Argonaut cannot open executable, script or shortcut attachments. Use Show in folder to locate the file.";

fn blocked() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, BLOCKED)
}

fn unsafe_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return true;
    };
    // Windows strips trailing spaces and dots when interpreting ordinary
    // paths, and a colon in a file component can name an alternate stream.
    if name.contains(':') {
        return true;
    }
    let name = name.trim_end_matches([' ', '.']);
    let ext = name.rsplit_once('.').map_or("", |(_, suffix)| suffix);
    let ext = ext.to_ascii_lowercase();
    if matches!(
        ext.as_str(),
        "exe"
            | "com"
            | "bat"
            | "cmd"
            | "sct"
            | "msc"
            | "gadget"
            | "diagcab"
            | "msi"
            | "msp"
            | "mst"
            | "scr"
            | "pif"
            | "cpl"
            | "dll"
            | "ocx"
            | "sys"
            | "drv"
            | "appx"
            | "appxbundle"
            | "msix"
            | "msixbundle"
            | "application"
            | "lnk"
            | "url"
            | "website"
            | "scf"
            | "search-ms"
            | "settingcontent-ms"
            | "reg"
            | "inf"
            | "hta"
            | "vbs"
            | "vbe"
            | "js"
            | "jse"
            | "mjs"
            | "cjs"
            | "ws"
            | "wsf"
            | "wsc"
            | "wsh"
            | "ps1"
            | "ps1xml"
            | "psd1"
            | "psm1"
            | "desktop"
            | "directory"
            | "service"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "ksh"
            | "csh"
            | "tcsh"
            | "run"
            | "bin"
            | "elf"
            | "so"
            | "appimage"
            | "deb"
            | "rpm"
            | "snap"
            | "flatpak"
            | "flatpakref"
            | "app"
            | "command"
            | "tool"
            | "terminal"
            | "workflow"
            | "action"
            | "scpt"
            | "scptd"
            | "applescript"
            | "pkg"
            | "mpkg"
            | "webloc"
            | "inetloc"
            | "dylib"
            | "kext"
            | "jar"
            | "py"
            | "pyw"
            | "pyc"
            | "pl"
            | "rb"
            | "lua"
            | "tcl"
            | "php"
            | "awk"
            | "ahk"
            | "au3"
    ) {
        return true;
    }
    #[cfg(windows)]
    if !ext.is_empty()
        && std::env::var("PATHEXT").is_ok_and(|extensions| {
            extensions
                .split(';')
                .any(|s| s.trim().trim_start_matches('.').eq_ignore_ascii_case(&ext))
        })
    {
        return true;
    }
    false
}

pub(crate) fn validate_attachment(path: &Path) -> io::Result<()> {
    if unsafe_name(path) {
        return Err(blocked());
    }
    let target = fs::canonicalize(path)?;
    if unsafe_name(&target) {
        return Err(blocked());
    }
    let metadata = fs::metadata(&target)?;
    if !metadata.is_file() {
        return Err(blocked());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if target.extension().is_none() && metadata.permissions().mode() & 0o111 != 0 {
            return Err(blocked());
        }
    }
    // Also reject common executable signatures when the downloader's
    // filename template or a symlink has hidden the original extension.
    let mut header = Vec::with_capacity(4);
    File::open(&target)?.take(4).read_to_end(&mut header)?;
    if header.starts_with(b"#!")
        || header.starts_with(b"\x7fELF")
        || header.starts_with(b"MZ")
        || matches!(
            header.as_slice(),
            [0xfe, 0xed, 0xfa, 0xce | 0xcf]
                | [0xce | 0xcf, 0xfa, 0xed, 0xfe]
                | [0xca, 0xfe, 0xba, 0xbe | 0xbf]
                | [0xbe | 0xbf, 0xba, 0xfe, 0xca]
        )
    {
        return Err(blocked());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_launchable_suffixes_and_accepts_regular_attachments() {
        for name in [
            "portrait.png.EXE. ",
            "setup.msi",
            "readme.lnk",
            "start.ps1",
            "open.desktop",
            "start.sh",
            "app.command",
            "script.scpt",
            "site.webloc",
            "photo.png:stream",
        ] {
            assert!(unsafe_name(Path::new(name)), "{name}");
        }
        for name in [
            "portrait.PNG",
            "video.mp4",
            "pack.7z",
            "guide.pdf",
            "notes.txt",
        ] {
            assert!(!unsafe_name(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn shell_open_checks_the_file_not_just_its_extension() {
        let dir = std::env::temp_dir().join(format!(
            "stashddl-attachment-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let disguised = dir.join("picture.jpg");
        fs::write(&disguised, b"\x7fELFfixture").unwrap();
        assert_eq!(
            validate_attachment(&disguised).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        let image = dir.join("image.png");
        fs::write(&image, b"\x89PNG").unwrap();
        assert!(validate_attachment(&image).is_ok());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let extensionless = dir.join("launcher");
            fs::write(&extensionless, b"fixture").unwrap();
            fs::set_permissions(&extensionless, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(
                validate_attachment(&extensionless).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
            let script = dir.join("script.sh");
            fs::write(&script, b"fixture").unwrap();
            let disguised_link = dir.join("link.png");
            std::os::unix::fs::symlink(script, &disguised_link).unwrap();
            assert_eq!(
                validate_attachment(&disguised_link).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
