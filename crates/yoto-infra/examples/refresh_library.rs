//! Refresh the default library without running queued imports or publications.
fn main() -> yoto_domain::Result<()> {
    let root = yoto_infra::default_profile()?;
    let tools = yoto_infra::media::Tools::at("/usr/bin".into());
    let count = yoto_infra::library::refresh_metadata(&root, &tools)?;
    println!("Checked {count} recordings");
    Ok(())
}
