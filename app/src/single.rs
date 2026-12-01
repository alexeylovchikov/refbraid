//! One running program per user: a folder opened from the file manager (or the command line)
//! while RefBraid already runs is handed to that program through a socket in the user's
//! runtime folder, which opens it as a tab and comes to the front, instead of a second window.
//! Unix only (Linux, macOS); elsewhere every start opens a window of its own. A debug build
//! listens apart from the installed program, so a program under development keeps its own.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

/// What a starting program writes before the folder, and what it waits to read back.
const OPEN: &str = "open";
const OK: &str = "ok";

/// The socket of the running program: in `$XDG_RUNTIME_DIR` (only this user's), else none.
pub fn socket_path() -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_absolute() && d.is_dir())?;
    Some(dir.join(if cfg!(debug_assertions) { "refbraid-dev.sock" } else { "refbraid.sock" }))
}

/// The folder in one message: the word, then the path, each on a line of its own.
fn message(folder: &Path) -> String {
    format!("{OPEN}\n{}\n", folder.display())
}

/// The folder a message names, if it is one.
fn folder_of(text: &str) -> Option<PathBuf> {
    let mut lines = text.lines();
    (lines.next() == Some(OPEN)).then_some(())?;
    lines.next().filter(|p| !p.is_empty()).map(PathBuf::from)
}

/// Give `folder` to the program that runs already, if one answers on `socket`.
#[cfg(unix)]
pub fn hand_over(socket: &Path, folder: &Path) -> bool {
    use std::io::{Read, Write};
    use std::time::Duration;
    let folder = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    let Ok(mut s) = std::os::unix::net::UnixStream::connect(socket) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(3)));
    if s.write_all(message(&folder).as_bytes()).is_err() {
        return false;
    }
    let _ = s.shutdown(std::net::Shutdown::Write);
    let mut answer = String::new();
    s.read_to_string(&mut answer).is_ok() && answer.trim() == OK
}

#[cfg(not(unix))]
pub fn hand_over(_socket: &Path, _folder: &Path) -> bool {
    false
}

/// Listen on `socket` for folders from programs started later; each one found is sent on the
/// channel and `wake` is called. A socket left by a program that has ended is taken over;
/// none when another program answers there.
#[cfg(unix)]
pub fn listen(socket: &Path, wake: impl Fn() + Send + 'static) -> Option<Receiver<PathBuf>> {
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    if socket.exists() {
        if UnixStream::connect(socket).is_ok() {
            return None;
        }
        let _ = std::fs::remove_file(socket);
    }
    let listener = UnixListener::bind(socket).ok()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(3)));
            let mut text = String::new();
            // Only a short message is read; anything else is not ours.
            let _ = (&mut s).take(64 * 1024).read_to_string(&mut text);
            if let Some(folder) = folder_of(&text) {
                if tx.send(folder).is_err() {
                    break;
                }
                wake();
                let _ = s.write_all(OK.as_bytes());
            }
        }
    });
    Some(rx)
}

#[cfg(not(unix))]
pub fn listen(_socket: &Path, _wake: impl Fn() + Send + 'static) -> Option<Receiver<PathBuf>> {
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_second_start_hands_its_folder_to_the_running_program() {
        let dir = std::env::temp_dir().join(format!("refbraid-single-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("test.sock");
        // Nobody listens: the folder is not handed over.
        assert!(!hand_over(&socket, &dir));
        let rx = listen(&socket, || {}).expect("listening");
        // A second program does not listen where one answers already.
        assert!(listen(&socket, || {}).is_none());
        let folder = dir.join("repo");
        std::fs::create_dir_all(&folder).unwrap();
        assert!(hand_over(&socket, &folder));
        let got = rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap();
        assert_eq!(got, std::fs::canonicalize(&folder).unwrap());
        // Not a message of ours: nothing comes.
        assert_eq!(folder_of("hello\n/x\n"), None);
        assert_eq!(folder_of("open\n\n"), None);
        assert_eq!(folder_of(&message(Path::new("/a b/Проект"))), Some(PathBuf::from("/a b/Проект")));
        // A socket left by a program that ended is taken over.
        drop(rx);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&socket, "").unwrap();
        assert!(listen(&socket, || {}).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
