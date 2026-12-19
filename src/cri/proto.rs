//! The CRI v1 messages that Bolt reads and writes, with the field numbers of
//! k8s.io/cri-api pkg/apis/runtime/v1/api.proto.
use crate::api::grpc::wire::{fields, Message};
use anyhow::Result;

/// The version of the CRI that this runtime implements.
pub(super) const API_VERSION: &str = "v1";

/// ImageSpec: only the reference matters to Bolt.
pub(super) fn image_spec(input: &[u8]) -> Result<String> {
    let mut image = String::new();
    fields(input, |number, value| {
        if number == 1 {
            image = value.text()?;
        }
        Ok(())
    })?;
    Ok(image)
}

/// The ImageSpec in field `spec` of a request, or an empty reference.
pub(super) fn spec_in(input: &[u8], spec: u64) -> Result<String> {
    let mut image = String::new();
    fields(input, |number, value| {
        if number == spec {
            image = image_spec(value.bytes()?)?;
        }
        Ok(())
    })?;
    Ok(image)
}

/// ListImagesRequest: the image of its ImageFilter, or nothing.
pub(super) fn list_filter(input: &[u8]) -> Result<String> {
    let mut image = String::new();
    fields(input, |number, value| {
        if number == 1 {
            image = spec_in(value.bytes()?, 1)?;
        }
        Ok(())
    })?;
    Ok(image)
}

/// AuthConfig of a PullImageRequest.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Auth {
    pub user: String,
    pub password: String,
    /// base64 of `user:password`, as in Docker's config.
    pub auth: String,
    pub identity_token: String,
    pub registry_token: String,
}

/// PullImageRequest: the image and its credentials.
pub(super) fn pull_request(input: &[u8]) -> Result<(String, Auth)> {
    let (mut image, mut auth) = (String::new(), Auth::default());
    fields(input, |number, value| {
        match number {
            1 => image = image_spec(value.bytes()?)?,
            2 => fields(value.bytes()?, |number, value| {
                match number {
                    1 => auth.user = value.text()?,
                    2 => auth.password = value.text()?,
                    3 => auth.auth = value.text()?,
                    5 => auth.identity_token = value.text()?,
                    6 => auth.registry_token = value.text()?,
                    _ => {}
                }
                Ok(())
            })?,
            _ => {}
        }
        Ok(())
    })?;
    Ok((image, auth))
}

/// One image of the store, as the kubelet sees it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Image {
    /// `sha256:` and the image ID. Also the answer to a pull.
    pub id: String,
    pub tags: Vec<String>,
    pub digests: Vec<String>,
    pub size: u64,
    pub uid: Option<i64>,
    pub user: String,
}

impl Image {
    pub(super) fn message(&self) -> Message {
        let mut message = Message::default().bytes(1, self.id.as_bytes());
        for tag in &self.tags {
            message = message.bytes(2, tag.as_bytes());
        }
        for digest in &self.digests {
            message = message.bytes(3, digest.as_bytes());
        }
        // The CRI requires a size above zero.
        message = message.number(4, self.size.max(1));
        if let Some(uid) = self.uid {
            // Int64Value: a present zero is root and must stay present.
            message = message.message(5, &Message::default().number(1, uid as u64));
        }
        message
            .bytes(6, self.user.as_bytes())
            .message(7, &Message::default().bytes(1, self.id.as_bytes()))
    }
}

/// StatusResponse. Pods need Bolt's API server, which also gives them
/// their network, so both conditions follow whether it answers.
pub(super) fn status(engine_up: bool) -> Message {
    let reason = if engine_up {
        ""
    } else {
        "BoltEngineNotRunning"
    };
    let condition = |kind: &str| {
        Message::default()
            .bytes(1, kind.as_bytes())
            .number(2, u64::from(engine_up))
            .bytes(3, reason.as_bytes())
            .bytes(
                4,
                match engine_up {
                    true => &b""[..],
                    false => b"start `bolt serve` for this store",
                },
            )
    };
    Message::default()
        .message(
            1,
            &Message::default()
                .message(1, &condition("RuntimeReady"))
                .message(1, &condition("NetworkReady")),
        )
        .message(3, &Message::default())
}

/// VersionResponse.
pub(super) fn version() -> Message {
    Message::default()
        .bytes(1, b"0.1.0")
        .bytes(2, b"bolt")
        .bytes(3, env!("CARGO_PKG_VERSION").as_bytes())
        .bytes(4, API_VERSION.as_bytes())
}

/// FilesystemUsage of the image store.
pub(super) fn filesystem(mountpoint: &str, used: u64, inodes: u64, nanos: u64) -> Message {
    let value = |n: u64| Message::default().number(1, n);
    let usage = Message::default()
        .number(1, nanos.max(1))
        .message(2, &Message::default().bytes(1, mountpoint.as_bytes()))
        .message(3, &value(used))
        .message(4, &value(inodes));
    Message::default().message(1, &usage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// The fields of a framed message, as numbers or text.
    fn decode(message: &Message) -> BTreeMap<u64, Vec<Vec<u8>>> {
        let frame = message.framed();
        let mut seen: BTreeMap<u64, Vec<Vec<u8>>> = BTreeMap::new();
        fields(&frame[5..], |number, value| {
            let bytes = match value.bytes() {
                Ok(bytes) => bytes.to_vec(),
                Err(_) => value.number()?.to_string().into_bytes(),
            };
            seen.entry(number).or_default().push(bytes);
            Ok(())
        })
        .unwrap();
        seen
    }

    #[test]
    fn pull_requests_carry_the_image_and_its_credentials() {
        let auth = Message::default()
            .bytes(1, b"me")
            .bytes(2, b"secret")
            .bytes(4, b"registry.test");
        let request = Message::default()
            .message(
                1,
                &Message::default().bytes(1, b"docker.io/library/nginx:1.29"),
            )
            .message(2, &auth);
        let frame = request.framed();
        let (image, auth) = pull_request(&frame[5..]).unwrap();
        assert_eq!(image, "docker.io/library/nginx:1.29");
        assert_eq!(
            (auth.user.as_str(), auth.password.as_str()),
            ("me", "secret")
        );
    }

    #[test]
    fn images_keep_root_and_a_size_above_zero() {
        let image = Image {
            id: "sha256:ab".into(),
            tags: vec!["a:1".into(), "b:2".into()],
            digests: vec![],
            size: 0,
            uid: Some(0),
            user: String::new(),
        };
        let seen = decode(&image.message());
        assert_eq!(seen[&1], [b"sha256:ab".to_vec()]);
        assert_eq!(seen[&2].len(), 2);
        assert_eq!(seen[&4], [b"1".to_vec()]);
        // An Int64Value of zero is an empty message, but it is present.
        assert_eq!(seen[&5], [Vec::<u8>::new()]);
    }

    #[test]
    fn the_status_names_both_conditions() {
        let seen = decode(&status(false));
        let conditions = &seen[&1][0];
        let mut kinds = Vec::new();
        fields(conditions, |_, condition| {
            fields(condition.bytes()?, |number, value| {
                if number == 1 {
                    kinds.push(value.text()?);
                }
                Ok(())
            })
        })
        .unwrap();
        assert_eq!(kinds, ["RuntimeReady", "NetworkReady"]);
        assert_eq!(decode(&version())[&4], [b"v1".to_vec()]);
    }
}
