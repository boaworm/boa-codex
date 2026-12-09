use super::*;
use flate2::Compression;
use flate2::write::GzEncoder;
use tempfile::tempdir;

#[test]
fn portable_root_manifest_can_be_unpacked() {
    let source = tempdir().expect("source tempdir");
    fs::write(
        source.path().join("plugin.json"),
        r#"{"$schema":"https://agent-plugins.org/schemas/1.0.0/plugin.schema.json","name":"portable"}"#,
    )
    .expect("write portable manifest");
    fs::create_dir_all(source.path().join("skills/demo")).expect("create skill directory");
    fs::write(source.path().join("skills/demo/SKILL.md"), "# Demo\n").expect("write skill");

    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    builder
        .append_path_with_name(source.path().join("plugin.json"), "plugin.json")
        .expect("archive portable manifest");
    builder
        .append_dir_all("skills", source.path().join("skills"))
        .expect("archive portable skills");
    let archive = builder
        .into_inner()
        .expect("finish tar archive")
        .finish()
        .expect("finish gzip archive");
    let destination = tempdir().expect("destination tempdir");
    unpack_plugin_bundle_tar_gz(&archive, destination.path(), 1024 * 1024)
        .expect("unpack portable plugin");

    assert!(destination.path().join("plugin.json").is_file());
    assert!(destination.path().join("skills/demo/SKILL.md").is_file());
}
