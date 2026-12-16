#![cfg(target_os = "linux")]

#[tokio::test]
async fn system_audio_pipeline() {
    let tools = yoto_infra::media::Tools::bundled().unwrap();
    assert_eq!(tools.ffmpeg, std::path::Path::new("/usr/bin/ffmpeg"));
    assert_eq!(tools.ffprobe, std::path::Path::new("/usr/bin/ffprobe"));
    yoto_infra::diagnostics::smoke(tools).await.unwrap();
}

#[test]
fn move_default_library() {
    if std::env::var_os("SPOOL_TEST_MIGRATION_HOME").is_none() {
        let home = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "move_default_library"])
            .env("HOME", home.path())
            .env("SPOOL_TEST_MIGRATION_HOME", home.path())
            .env_remove("XDG_DATA_HOME")
            .env_remove("YOTO_PROFILE")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let home = std::env::home_dir().unwrap();
    assert_eq!(
        Some(home.clone().into_os_string()),
        std::env::var_os("SPOOL_TEST_MIGRATION_HOME")
    );
    let old = home.join(".local/share/spool");
    std::fs::create_dir_all(&old).unwrap();
    let namespace = yoto_infra::profile_namespace(&old);
    let key = [42; 32];
    let path = old.join("catalogue.db");
    let db = yoto_infra::db::Database::open(&path, &key).unwrap();
    db.save_playlist(&yoto_domain::Playlist::new("Keep me".into()).unwrap())
        .unwrap();
    drop(db);
    let new = yoto_infra::default_profile().unwrap();
    assert_eq!(new, home.join("Audio/Spool"));
    assert_eq!(new, yoto_infra::default_profile().unwrap());
    assert_eq!(old.canonicalize().unwrap(), new);
    assert_eq!(yoto_infra::profile_namespace(&new), namespace);
    let db = yoto_infra::db::Database::open(&new.join("catalogue.db"), &key).unwrap();
    assert_eq!(
        db.list::<yoto_domain::Playlist>(yoto_infra::db::Table::Playlist)
            .unwrap()[0]
            .title,
        "Keep me"
    );
}

#[test]
fn m4b_preserves_metadata_chapters_and_preview() {
    use yoto_domain::*;
    let dir = tempfile::tempdir().unwrap();
    let tools = yoto_infra::media::Tools::bundled().unwrap();
    let store = yoto_infra::assets::AssetStore::new(dir.path().join("profile"), [7; 32]).unwrap();
    let metadata = dir.path().join("book.txt");
    let path = dir.path().join("example.M4B");
    std::fs::write(
        &metadata,
        ";FFMETADATA1
title=Mountain Trail
artist=Test Reader
[CHAPTER]
TIMEBASE=1/1000
START=0
END=1500
title=Opening
[CHAPTER]
TIMEBASE=1/1000
START=1500
END=3000
title=Summit
",
    )
    .unwrap();
    assert!(
        std::process::Command::new(&tools.ffmpeg)
            .args(["-v", "error", "-f", "lavfi", "-i", "sine=duration=3", "-i"])
            .arg(metadata)
            .args([
                "-map_metadata",
                "1",
                "-map_chapters",
                "1",
                "-c:a",
                "aac",
                "-f",
                "ipod"
            ])
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    let (book, asset, mut recipe, _) = yoto_infra::sources::import(
        &tools,
        &store,
        &ImportSelection::LocalFile { path: path.clone() },
    )
    .unwrap();
    assert_eq!(book.title, "Mountain Trail");
    assert_eq!(book.author, "Test Reader");
    assert_eq!(book.album.unwrap().name, "Mountain Trail");
    assert_eq!(book.chapters.len(), 2);
    assert_eq!(book.chapters[1].title, "Summit");
    assert_eq!(book.chapters[1].start.micros(), 1_500_000);
    assert_eq!(plan_chapters(recipe.trim, &book.chapters).len(), 2);
    let original = store.materialize(&asset).unwrap();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        std::fs::read(original.path()).unwrap()
    );
    recipe.trim = TrimRange::new(
        book.chapters[1].start,
        book.info.duration,
        book.info.duration,
    )
    .unwrap();
    let preview = tools
        .preview(
            original.path(),
            &dir.path().join("chapter.wav"),
            recipe.trim,
        )
        .unwrap();
    assert!((preview.duration.seconds() - 1.5).abs() < 0.05);
    let encoded = tools
        .encode(original.path(), &dir.path().join("chapter.mp3"), &recipe)
        .unwrap();
    assert!((encoded.duration.seconds() - 1.5).abs() < 0.1);
}

#[test]
fn album_edits_preserve_chapter_order_and_decoded_audio() {
    use std::process::Command;
    let root = tempfile::tempdir().unwrap();
    let meta = root.path().join("chapters");
    std::fs::write(&meta,";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=1000\ntitle=Long introduction\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=1000\nEND=2000\ntitle=End\n").unwrap();
    for ext in ["mp3", "m4b"] {
        let path = root.path().join(format!("test.{ext}"));
        assert!(
            Command::new("ffmpeg")
                .args(["-v", "error", "-f", "lavfi", "-i", "sine=duration=2", "-i"])
                .arg(&meta)
                .args(["-map_chapters", "1"])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let measure = || {
            let chapters = Command::new("ffprobe")
                .args(["-v", "error", "-show_chapters"])
                .arg(&path)
                .output()
                .unwrap();
            let audio = Command::new("ffmpeg")
                .args(["-v", "error", "-i"])
                .arg(&path)
                .args(["-map", "0:a", "-f", "hash", "-"])
                .output()
                .unwrap();
            assert!(chapters.status.success() && audio.status.success());
            assert!(String::from_utf8_lossy(&chapters.stdout).contains("Long introduction"));
            (chapters.stdout, audio.stdout)
        };
        let before = measure();
        assert!(
            Command::new("/usr/bin/python3")
                .args(["-I", "-c", include_str!("../src/album.py")])
                .arg(&path)
                .env("SPOOL_ALBUM", "Café Music")
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(before, measure());
    }
}
