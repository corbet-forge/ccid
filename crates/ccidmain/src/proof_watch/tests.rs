use super::{linux::*, *};
use rustix::fs::inotify::ReadFlags;
use std::{collections::HashMap, io::Read};

fn file(name: &str, checkout: bool) -> File {
    File {
        name: name.into(),
        checkout,
    }
}

fn opened(first: &str, others: usize, outside: bool) -> Answer {
    Answer::Opened {
        first: first.into(),
        others,
        outside,
    }
}

/// Only a queue that was read to its end and holds no opening says that nothing was opened.
#[test]
fn a_lost_event_is_never_taken_for_no_opening() {
    let names = HashMap::from([
        (1, file("a", false)),
        (2, file("b", false)),
        (3, file("c", true)),
        (4, File::default()),
    ]);
    let ask = |events: &[(i32, ReadFlags)]| answer(&names, events, None);
    assert_eq!(ask(&[]), Answer::Untouched);
    // A file that was removed was not read.
    assert_eq!(ask(&[(1, ReadFlags::IGNORED)]), Answer::Untouched);
    for lost in [ReadFlags::QUEUE_OVERFLOW, ReadFlags::UNMOUNT] {
        assert!(matches!(ask(&[(-1, lost)]), Answer::Unknown(_)));
        assert_eq!(
            ask(&[(-1, lost), (2, ReadFlags::OPEN)]),
            opened("b", 0, false)
        );
    }
    assert!(matches!(
        answer(&names, &[], Some("unreadable".into())),
        Answer::Unknown(_)
    ));
    let open = ReadFlags::OPEN;
    assert_eq!(
        ask(&[(2, open), (1, open), (2, open)]),
        opened("b", 1, false)
    );
    assert_eq!(ask(&[(3, open)]), opened("c", 0, true));
    // A file says more than an object of git's.
    assert_eq!(ask(&[(4, open), (1, open)]), opened("a", 1, false));
    assert_eq!(ask(&[(3, open), (1, open)]), opened("c", 1, false));
}

/// The watch lies on the file itself: every name that reaches it counts, a look at it does not.
#[test]
fn a_file_is_watched_under_every_name() {
    let folder = tempfile::tempdir().unwrap();
    let path = |name: &str| folder.path().join(name);
    let watches = |name: &str| {
        fs::write(path(name), "x").unwrap();
        Watches::set(std::iter::once((path(name), file(name, false)))).unwrap()
    };
    let read = |path: PathBuf| fs::File::open(path).unwrap().read(&mut [0; 1]).unwrap();

    let looked = watches("looked");
    fs::metadata(path("looked")).unwrap();
    fs::read_dir(folder.path()).unwrap().for_each(drop);
    fs::hard_link(path("looked"), path("looked-2")).unwrap();
    fs::remove_file(path("looked")).unwrap();
    assert_eq!(looked.read(), Answer::Untouched);
    read(path("looked-2"));
    assert_eq!(looked.read(), opened("looked", 0, false));

    let moved = watches("moved");
    fs::rename(path("moved"), path("moved-2")).unwrap();
    std::os::unix::fs::symlink("moved-2", path("link")).unwrap();
    assert_eq!(moved.read(), Answer::Untouched);
    read(path("link"));
    assert_eq!(moved.read(), opened("moved", 0, false));
}

/// A descriptor that the caller opened before the run is read without opening the file.
#[test]
fn a_file_that_was_open_before_is_seen_when_it_is_read() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("a");
    fs::write(&path, "x").unwrap();
    let mut held = fs::File::open(&path).unwrap();
    let watches = Watches::set(std::iter::once((path, file("a", false)))).unwrap();
    assert_eq!(watches.read(), Answer::Untouched);
    held.read_exact(&mut [0; 1]).unwrap();
    assert_eq!(watches.read(), opened("a", 0, false));
}

/// A watch that cannot be set ends the run before its first command.
#[test]
fn a_run_that_cannot_be_watched_is_not_started() {
    let folder = tempfile::tempdir().unwrap();
    let files = ["gone".to_owned()];
    let watched = Watched {
        files: &files,
        copy: folder.path(),
        checkout: folder.path(),
        objects: &[],
    };
    let soon = || Instant::now() + Duration::from_secs(20);
    let (outcome, answer) = watch(&watched, |meet| announce(meet, folder.path(), soon()));
    assert!(outcome.is_err());
    assert!(matches!(answer, Answer::Refused(_)), "{answer:?}");
}

/// A run says that it starts and how it ended. Without either nothing is known of it.
#[test]
fn a_run_that_does_not_say_how_it_went_proves_nothing() {
    let folder = tempfile::tempdir().unwrap();
    fs::write(folder.path().join("a"), "x").unwrap();
    let files = ["a".to_owned()];
    let watched = Watched {
        files: &files,
        copy: folder.path(),
        checkout: folder.path(),
        objects: &[],
    };
    let run = |ended: Option<&str>| {
        watch(&watched, |meet| {
            announce(
                meet,
                folder.path(),
                Instant::now() + Duration::from_secs(20),
            )?;
            ended.map_or(Ok(()), |text| put(meet, ENDED, text))
        })
        .1
    };
    assert_eq!(run(Some("")), Answer::Untouched);
    assert_eq!(run(Some("one lives")), Answer::Unknown("one lives".into()));
    assert!(matches!(run(None), Answer::Unknown(_)));
    assert_eq!(watch(&watched, |_| Ok(())).1, Answer::Unstarted);
}

/// A variable that names the checkout names the copy in a proving run. What the copy does not hold stays.
#[test]
fn a_variable_that_names_the_checkout_names_the_copy() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let (checkout, copy) = (root.join("checkout"), root.join("copy"));
    for path in [
        checkout.join("src"),
        checkout.join("target"),
        copy.join("src"),
    ] {
        fs::create_dir_all(path).unwrap();
    }
    let mut environment = Environment::new();
    for (name, value) in [
        ("WORKSPACE", checkout.clone()),
        ("SOURCES", checkout.join("src")),
        ("CARGO_TARGET_DIR", checkout.join("target")),
        ("ELSEWHERE", root.clone()),
        ("RELATIVE", "src".into()),
    ] {
        set(&mut environment, name, value);
    }
    let moved = relocated(&environment, &checkout, &copy);
    let value = |name: &str| PathBuf::from(&moved[OsStr::new(name)]);
    assert_eq!(value("WORKSPACE"), copy);
    assert_eq!(value("SOURCES"), copy.join("src"));
    assert_eq!(value("CARGO_TARGET_DIR"), checkout.join("target"));
    assert_eq!(value("ELSEWHERE"), root);
    assert_eq!(value("RELATIVE"), Path::new("src"));
}
