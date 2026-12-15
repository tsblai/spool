#![cfg(target_os = "linux")]

#[tokio::test]
async fn system_audio_pipeline() {
    let tools = yoto_infra::media::Tools::bundled().unwrap();
    assert_eq!(tools.ffmpeg, std::path::Path::new("/usr/bin/ffmpeg"));
    assert_eq!(tools.ffprobe, std::path::Path::new("/usr/bin/ffprobe"));
    yoto_infra::diagnostics::smoke(tools).await.unwrap();
}
