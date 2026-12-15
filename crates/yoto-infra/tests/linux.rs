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
