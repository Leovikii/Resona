// SPDX-License-Identifier: GPL-3.0-only
use base64::Engine;
use semver::Version;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use super::ApplicationUpdateFailure;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BuildIdentity {
    pub run_number: u64,
    pub run_attempt: u64,
    pub sha: String,
}

impl BuildIdentity {
    pub fn current() -> Option<Self> {
        Some(Self {
            run_number: option_env!("RESONA_BUILD_NUMBER")?.parse().ok()?,
            run_attempt: option_env!("RESONA_BUILD_ATTEMPT")?.parse().ok()?,
            sha: option_env!("RESONA_BUILD_SHA")?.to_owned(),
        })
        .filter(Self::valid)
    }

    pub fn id(&self) -> String {
        format!(
            "b{}.{}-g{}",
            self.run_number,
            self.run_attempt,
            &self.sha[..7]
        )
    }

    fn valid(&self) -> bool {
        self.run_number > 0
            && self.run_attempt > 0
            && self.sha.len() == 40
            && self
                .sha
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    }
}

pub fn parse_tag(tag: &str) -> Option<Version> {
    Version::parse(tag.strip_prefix('v')?).ok()
}

pub fn is_newer(version: &Version, current: &Version, preview: bool) -> bool {
    version.cmp_precedence(current).is_gt() && (preview || version.pre.is_empty())
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatformAsset {
    pub url: String,
    pub signature: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    schema: u32,
    version: Version,
    tag: String,
    channel: String,
    build: BuildIdentity,
    platforms: HashMap<String, PlatformAsset>,
}

pub fn verify_signature(
    bytes: &[u8],
    signature: &str,
    public_key: &str,
) -> Result<(), ApplicationUpdateFailure> {
    let decode = |value: &str| -> Result<String, ApplicationUpdateFailure> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(value.trim())
            .map_err(invalid)?;
        String::from_utf8(bytes).map_err(invalid)
    };
    let key = minisign_verify::PublicKey::decode(&decode(public_key)?).map_err(invalid)?;
    let signature = minisign_verify::Signature::decode(&decode(signature)?).map_err(invalid)?;
    key.verify(bytes, &signature, true).map_err(invalid)
}

pub fn verified_asset(
    bytes: &[u8],
    signature: &str,
    public_key: &str,
    tag: &str,
    version: &Version,
    platform: &str,
) -> Result<PlatformAsset, ApplicationUpdateFailure> {
    verify_signature(bytes, signature, public_key)?;
    validate_manifest(bytes, tag, version, platform)
}

fn validate_manifest(
    bytes: &[u8],
    tag: &str,
    version: &Version,
    platform: &str,
) -> Result<PlatformAsset, ApplicationUpdateFailure> {
    let manifest: Manifest = serde_json::from_slice(bytes).map_err(invalid)?;
    if !manifest.build.valid() {
        return Err(invalid("invalid build identity"));
    }
    let expected_tag = format!("v{version}");
    if manifest.schema != 1
        || manifest.version != *version
        || manifest.tag != tag
        || expected_tag != tag
        || manifest.channel
            != if version.pre.is_empty() {
                "stable"
            } else {
                "preview"
            }
        || manifest.platforms.is_empty()
        || manifest.platforms.len() > 2
    {
        return Err(invalid("manifest identity does not match selected release"));
    }
    let asset = manifest
        .platforms
        .get(platform)
        .ok_or_else(|| invalid("missing platform asset"))?;
    let prefix = format!("https://github.com/Leovikii/Resona/releases/download/{tag}/");
    let name = asset
        .url
        .strip_prefix(&prefix)
        .ok_or_else(|| invalid("installer URL is outside selected release"))?;
    let expected_name = match platform {
        "windows-x86_64" => format!("Resona_{version}_windows_x86_64-setup.exe"),
        "linux-x86_64" => format!(
            "resona-{}-1-x86_64.pkg.tar.zst",
            version
                .to_string()
                .replace("-alpha.", "alpha")
                .replace("-beta.", "beta")
                .replace("-rc.", "rc")
        ),
        _ => return Err(invalid("unsupported platform")),
    };
    if name != expected_name || asset.signature.trim().is_empty() {
        return Err(invalid("invalid platform asset or signature"));
    }
    Ok(asset.clone())
}

fn invalid(error: impl std::fmt::Display) -> ApplicationUpdateFailure {
    ApplicationUpdateFailure::new(
        "update_manifest_invalid",
        format!("update manifest verification failed: {error}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn build(number: u64, attempt: u64) -> BuildIdentity {
        BuildIdentity {
            run_number: number,
            run_attempt: attempt,
            sha: "a".repeat(40),
        }
    }

    #[test]
    fn updates_require_a_higher_version_and_respect_the_preview_channel() {
        let current = Version::parse("0.3.0-alpha.1").unwrap();
        assert!(!is_newer(&current, &current, true));
        assert!(!is_newer(&Version::parse("0.2.1").unwrap(), &current, true));
        assert!(is_newer(
            &Version::parse("0.3.0-alpha.2").unwrap(),
            &current,
            true
        ));
        assert!(!is_newer(
            &Version::parse("0.3.0-alpha.2").unwrap(),
            &current,
            false
        ));
        assert!(is_newer(&Version::parse("0.3.0").unwrap(), &current, false));
        assert!(!is_newer(
            &Version::parse("0.3.0-alpha.1+build.99").unwrap(),
            &current,
            true
        ));
    }

    #[test]
    fn tags_use_the_application_version_only() {
        assert!(parse_tag("v0.3.0-alpha.1").is_some());
        assert!(parse_tag("v0.3.0").is_some());
        for tag in [
            "preview-v0.3.0-alpha.1-b42.1-gaaaaaaa",
            "v0.3.0-alpha.01",
            "0.3.0",
        ] {
            assert!(parse_tag(tag).is_none(), "{tag}");
        }
    }

    #[test]
    fn tauri_signature_fixture_verifies_and_modified_bytes_are_rejected() {
        let bytes = include_bytes!("../../../tests/fixtures/update/latest.json");
        let signature = include_str!("../../../tests/fixtures/update/latest.json.sig");
        let public_key = include_str!("../../../tests/fixtures/update/public-key.txt");
        let version = Version::parse("0.3.0-alpha.1").unwrap();
        let tag = "v0.3.0-alpha.1";
        verified_asset(
            bytes,
            signature,
            public_key,
            tag,
            &version,
            "windows-x86_64",
        )
        .expect("the fixture must retain its exact signed bytes after checkout");
        let crlf = String::from_utf8(bytes.to_vec())
            .unwrap()
            .replace('\n', "\r\n");
        assert!(verified_asset(
            crlf.as_bytes(),
            signature,
            public_key,
            tag,
            &version,
            "windows-x86_64"
        )
        .is_err());
        let mut changed = bytes.to_vec();
        changed.push(b' ');
        assert!(verified_asset(
            &changed,
            signature,
            public_key,
            tag,
            &version,
            "windows-x86_64"
        )
        .is_err());
        assert!(verified_asset(bytes, "", public_key, tag, &version, "windows-x86_64").is_err());
        assert!(verified_asset(
            bytes,
            signature,
            public_key,
            "other-tag",
            &version,
            "windows-x86_64"
        )
        .is_err());
    }

    #[test]
    fn manifest_is_bound_to_version_tag_and_installer() {
        let tag = "v0.3.0-alpha.1";
        let version = Version::parse("0.3.0-alpha.1").unwrap();
        let mut json = serde_json::json!({"schema": 1, "version": version, "tag": tag, "channel": "preview", "build": build(42,1), "platforms": {"windows-x86_64": {"url": format!("https://github.com/Leovikii/Resona/releases/download/{tag}/Resona_{version}_windows_x86_64-setup.exe"), "signature":"installer-signature"}}});
        let bytes = serde_json::to_vec(&json).unwrap();
        assert!(validate_manifest(&bytes, tag, &version, "windows-x86_64").is_ok());
        assert!(validate_manifest(&bytes, "other-tag", &version, "windows-x86_64").is_err());
        assert!(verified_asset(&bytes, "", "", tag, &version, "windows-x86_64").is_err());
        json["build"]["runNumber"] = 0.into();
        assert!(validate_manifest(
            &serde_json::to_vec(&json).unwrap(),
            tag,
            &version,
            "windows-x86_64"
        )
        .is_err());
        json["build"] = serde_json::to_value(build(42, 1)).unwrap();
        json["platforms"]["windows-x86_64"]["url"] = "https://example.com/setup.exe".into();
        assert!(validate_manifest(
            &serde_json::to_vec(&json).unwrap(),
            tag,
            &version,
            "windows-x86_64"
        )
        .is_err());
    }

    #[test]
    fn linux_preview_and_stable_assets_share_package_name() {
        for raw in ["0.3.0-alpha.4", "0.3.0-beta.1", "0.3.0-rc.1", "0.3.0"] {
            let version = Version::parse(raw).unwrap();
            let tag = format!("v{raw}");
            let package_version = raw
                .replace("-alpha.", "alpha")
                .replace("-beta.", "beta")
                .replace("-rc.", "rc");
            let json = serde_json::json!({"schema":1,"version":version,"tag":tag,"channel":if version.pre.is_empty() { "stable" } else { "preview" },"build":build(42,1),"platforms":{"linux-x86_64":{"url":format!("https://github.com/Leovikii/Resona/releases/download/{tag}/resona-{package_version}-1-x86_64.pkg.tar.zst"),"signature":"package-signature"}}});
            assert!(validate_manifest(
                &serde_json::to_vec(&json).unwrap(),
                &tag,
                &version,
                "linux-x86_64"
            )
            .is_ok());
        }
    }

    #[test]
    fn linux_assets_cannot_select_windows_or_unrelated_packages() {
        let version = Version::parse("0.3.0-alpha.3").unwrap();
        let tag = "v0.3.0-alpha.3";
        let mut json = serde_json::json!({"schema":1,"version":version,"tag":tag,"channel":"preview","build":build(42,1),"platforms":{"linux-x86_64":{"url":format!("https://github.com/Leovikii/Resona/releases/download/{tag}/resona-0.3.0alpha3-1-x86_64.pkg.tar.zst"),"signature":"package-signature"}}});
        assert!(validate_manifest(
            &serde_json::to_vec(&json).unwrap(),
            tag,
            &version,
            "linux-x86_64"
        )
        .is_ok());
        assert!(validate_manifest(
            &serde_json::to_vec(&json).unwrap(),
            tag,
            &version,
            "windows-x86_64"
        )
        .is_err());
        for name in [
            "other-0.3.0alpha3-1-x86_64.pkg.tar.zst",
            "resona-0.3.0alpha4-1-x86_64.pkg.tar.zst",
            "Resona_0.3.0-alpha.3_windows_x86_64-setup.exe",
        ] {
            json["platforms"]["linux-x86_64"]["url"] =
                format!("https://github.com/Leovikii/Resona/releases/download/{tag}/{name}").into();
            assert!(validate_manifest(
                &serde_json::to_vec(&json).unwrap(),
                tag,
                &version,
                "linux-x86_64"
            )
            .is_err());
        }
    }
}
