//! 実際のカーネルでの、erofs イメージからの起動。

#[cfg(not(kernel_linked))]
#[test]
#[ignore = "kernel/out がない。kernel/build.sh を実行する"]
fn kernel() {}

#[cfg(kernel_linked)]
mod common;

#[cfg(kernel_linked)]
mod linked {
    use std::fs::{self, File};
    use std::io::{self, Write};
    use std::os::fd::{AsFd, AsRawFd, FromRawFd};
    use std::os::unix::fs::FileExt;
    use std::path::Path;
    use std::time::Instant;

    use sandbox_worker::session::{self, Command, Event, ExitStatus, Session};
    use sandbox_worker::{Config, Exit, Halt, Image, ImageError};

    use super::common::{Machine, TIMEOUT, config};

    fn alpine() -> Vec<u8> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../images/out/alpine.erofs");
        fs::read(path).expect("images/out/alpine.erofs がない。images/fetch.sh を実行する")
    }

    /// 名前のないファイル。書き込めるため、ホストが書けば中身が変わる。
    fn file(content: &[u8]) -> File {
        // SAFETY: 名前は NUL で終わる
        let fd = unsafe { libc::memfd_create(c"image".as_ptr(), libc::MFD_CLOEXEC) };
        assert!(fd >= 0);
        // SAFETY: 今作った fd で、他に持つ者はいない
        let mut file = unsafe { File::from_raw_fd(fd) };
        file.write_all(content).unwrap();
        file
    }

    fn boot(image: Image) -> Machine {
        Machine::boot(Config {
            image: Some(image),
            ..config(128)
        })
    }

    fn start(machine: &Machine, user: &str, script: &str) -> Session {
        let command = Command::new(&["sh", "-c", script], [("LANG", "C")], "/", user).unwrap();
        let mut session = Session::new(machine.connect(session::PORT), command);
        session.end_stdin();
        session
    }

    /// シェルで動かし、stdout と stderr を届いた順に合わせた物と、終了状態を返す。
    fn sh(machine: &Machine, user: &str, script: &str) -> (String, ExitStatus) {
        let mut session = start(machine, user, script);
        let start = Instant::now();
        let mut output = Vec::new();
        loop {
            assert!(start.elapsed() < TIMEOUT, "{}", machine.console());
            match session.poll().unwrap() {
                Some(Event::Stdout(data) | Event::Stderr(data)) => output.extend(data),
                Some(Event::Exited(status)) => return (String::from_utf8(output).unwrap(), status),
                Some(Event::StartFailed(message)) => panic!("{message}"),
                None => wait(&session),
            }
        }
    }

    fn wait(session: &Session) {
        let mut fd = libc::pollfd {
            fd: session.as_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd は呼び出しの間有効
        unsafe { libc::poll(&mut fd, 1, TIMEOUT.as_millis() as i32) };
    }

    fn succeed(machine: &Machine, user: &str, script: &str) -> String {
        let (output, status) = sh(machine, user, script);
        assert_eq!(status, ExitStatus::Code(0), "{script}: {output}");
        output
    }

    #[test]
    fn alpine_runs_commands_as_an_ordinary_user() {
        let content = alpine();
        let image = file(&content);
        let start_time = Instant::now();
        let machine = boot(Image::new(image.try_clone().unwrap()).unwrap());
        let ids = succeed(&machine, "user", "id -u; id -g; id -un; pwd");
        let ready = start_time.elapsed();
        assert_eq!(ids, "1000\n1000\nuser\n/\n");

        // 基本シェルではなく、このイメージがルートになっている
        let base = succeed(&machine, "user", "cat /run/kw-base");
        for line in ["name=alpine", "upper=tmpfs", "dev=/dev/wda", "fstype=erofs"] {
            assert!(base.lines().any(|l| l == line), "{line} がない:\n{base}");
        }
        let release = succeed(&machine, "user", "cat /etc/os-release");
        assert!(release.contains("ID=alpine\n"), "{release}");

        // 変更はゲストの RAM に入り、次のコマンドからも見える
        succeed(&machine, "user", "echo mine >/home/user/file");
        succeed(
            &machine,
            "root",
            "echo changed >/etc/os-release; rm /etc/passwd-; sync",
        );
        assert_eq!(
            succeed(&machine, "user", "cat /home/user/file /etc/os-release"),
            "mine\nchanged\n"
        );

        // デバイスには root でも書けない
        assert_eq!(
            succeed(
                &machine,
                "root",
                "cat /sys/block/wda/ro /sys/block/wda/size"
            ),
            format!("1\n{}\n", content.len() / 512)
        );
        let write =
            "blockdev --setrw /dev/wda; dd if=/dev/zero of=/dev/wda bs=4096 count=1 conv=fsync";
        let (output, status) = sh(&machine, "root", write);
        assert_ne!(status, ExitStatus::Code(0), "{output}");

        let mut off = start(&machine, "root", "poweroff -f");
        while let Ok(event) = off.poll() {
            assert!(start_time.elapsed() < TIMEOUT, "{event:?}");
            if event.is_none() {
                wait(&off);
            }
        }
        assert_eq!(machine.finish().exit, Exit::Halt(Halt::PowerOff));
        let mut after = vec![0; content.len()];
        image.read_exact_at(&mut after, 0).unwrap();
        assert!(after == content, "イメージが書き換わった");
        assert_eq!(image.metadata().unwrap().len(), content.len() as u64);
        writeln!(
            io::stderr(),
            "Alpine の最初のコマンドまで: {} ms",
            ready.as_millis()
        )
        .unwrap();
    }

    #[test]
    fn unusable_images_are_refused_before_boot() {
        let mut other = alpine();
        let label = other.windows(6).position(|w| w == b"kwroot").unwrap();
        other[label + 5] = b'!';
        let error = Image::new(file(&other)).unwrap_err();
        assert!(matches!(&error, ImageError::Label(l) if l == "kwroo!"));

        let whole = alpine();
        let error = Image::new(file(&whole[..whole.len() - 1])).unwrap_err();
        assert!(matches!(error, ImageError::Truncated { .. }), "{error}");

        let error = Image::new(file(&vec![0; whole.len()])).unwrap_err();
        assert!(matches!(error, ImageError::NotErofs), "{error}");
    }

    /// 検査の後で読めなくなったイメージでは、ゲストが基本シェルで起動する。ホストは止まらず、
    /// `/run/kw-base` で見分けられる。
    #[test]
    fn damage_behind_the_superblock_can_be_told_from_the_guest() {
        let mut damaged = alpine();
        damaged[4096..].fill(0xff);
        let damaged = Image::new(file(&damaged)).unwrap();
        let cut = file(&alpine());
        let shared = cut.try_clone().unwrap();
        let cut = Image::new(cut).unwrap();
        shared.set_len(4096).unwrap();
        for image in [damaged, cut] {
            let machine = boot(image);
            let base = succeed(&machine, "root", "cat /run/kw-base");
            assert!(base.contains("upper=none\n"), "{base}");
            assert!(base.contains("why="), "{base}");
        }
    }
}
