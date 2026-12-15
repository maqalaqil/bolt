//! Build a native, single-layer Docker save file from the offline Alpine fixture.
use flate2::read::MultiGzDecoder;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{env, fs, io::Read, path::Path};

pub fn archive(output: &Path, config: Value) {
    let fixture = env::var_os("BOLT_TEST_ROOTFS").expect("set BOLT_TEST_ROOTFS");
    let bytes = fs::read(fixture).unwrap();
    let layer = if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut tar = Vec::new();
        MultiGzDecoder::new(bytes.as_slice())
            .read_to_end(&mut tar)
            .unwrap();
        tar
    } else {
        bytes
    };
    let digest = format!("{:x}", Sha256::digest(&layer));
    let layer_name = format!("{digest}/layer.tar");
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    };
    let metadata = serde_json::to_vec(&json!({
        "architecture": arch,
        "os": "linux",
        "config": config,
        "rootfs": {"type": "layers", "diff_ids": [format!("sha256:{digest}")]},
        "history": [{"created_by": "bolt integration test"}]
    }))
    .unwrap();
    let config_name = format!("{:x}.json", Sha256::digest(&metadata));
    let manifest = serde_json::to_vec(&json!([{
        "Config": config_name, "RepoTags": ["bolt-local:test"], "Layers": [layer_name]
    }]))
    .unwrap();

    let mut image = tar::Builder::new(fs::File::create(output).unwrap());
    for (name, data) in [
        ("manifest.json", manifest),
        (&config_name, metadata),
        (&layer_name, layer),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_size(data.len() as u64);
        header.set_cksum();
        image
            .append_data(&mut header, name, data.as_slice())
            .unwrap();
    }
    image.finish().unwrap();
}
