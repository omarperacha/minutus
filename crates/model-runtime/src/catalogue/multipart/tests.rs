use std::error::Error;

use serde_json::{Value, json};

use crate::{CatalogueError, ModelCatalogue, ModelPlatform, bundled_catalogue};

fn document() -> Result<Value, serde_json::Error> {
    serde_json::from_str(include_str!("../../../catalogue/v5.json"))
}

#[test]
fn qualified_qwen4_release_has_four_independently_addressable_files() -> Result<(), Box<dyn Error>>
{
    let catalogue = bundled_catalogue()?;
    let release = catalogue.models().last().ok_or("missing release")?;
    let bundle = release.multipart().ok_or("missing bundle")?;
    assert_eq!(release.key().id(), "qwen/qwen4-35b-a3b");
    assert_eq!(
        release.key().version(),
        "06c1bf24df22f0045948928730f4ac8169a81f30"
    );
    assert_eq!(
        release.backend_compatibility_version(),
        "74e7f44650e264c311e777cd894e24f9847dc050"
    );
    assert_eq!(
        bundle.source(),
        (
            "Qwen/Qwen4-35B-A3B",
            "849378c8db0d4537b7c6731738147378729d8920"
        )
    );
    assert_eq!(
        bundle.conversion_repository(),
        "ggml-org/Qwen4-35B-A3B-GGUF"
    );
    assert_eq!(
        bundle.adapter(),
        (
            "qwen4-reference-v1",
            "65b904c1196040fce39387469b9c94a80d005a031eef441fdcdc282f2ee50ad7"
        )
    );
    assert_eq!(
        bundle.tokenizer_digests(),
        (
            "0962a705e31bbe4a227efd28017240ad97378a5aeb16ea0fa0b818048dda7315",
            "905ca410d792e6ac350c8b3047f49ea51ab5e9a2e83f054226a68cf458112d15",
        )
    );
    assert_eq!(
        bundle.runtime_patch_sha256(),
        "73fb7dd4bb5afaee82e46da685842dd7ba24e6dc90a140bd9bd58bdd74c19340"
    );
    let files: Vec<_> = release.required_artifacts().collect();
    assert_eq!(release.weight_artifacts().count(), 3);
    assert_eq!(release.companions().len(), 1);
    assert_eq!(files.len(), 4);
    let expected = [
        (
            "Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf",
            10_948_032,
            "3541f3a49fa532033534566924d059f408365636fb0bb7e43743e3a1868e972c",
        ),
        (
            "Qwen4-35B-A3B-Q4_K_M-00002-of-00003.gguf",
            27_989_660_224,
            "5adee87dac6970b651dae0221d822f8ffbe99f3dbd49b9f654c750ae091a0634",
        ),
        (
            "Qwen4-35B-A3B-Q4_K_M-00003-of-00003.gguf",
            4_897_230_240,
            "70d8ede707bb6c36bdd91c3d728b76378e61a991177cdcc7b65bee70dde5f5e7",
        ),
        (
            "mmproj-Qwen4-35B-A3B-Q8_0.gguf",
            614_194_208,
            "a9a7a9f782a7865bf7df063814d0c7914d4c726979c397f9bcad7bd8a79cc491",
        ),
    ];
    for (artifact, (filename, bytes, sha256)) in files.iter().zip(expected) {
        assert_eq!(artifact.key().model(), release.key());
        assert_eq!(artifact.file_name(), filename);
        assert_eq!(artifact.download_bytes(), bytes);
        assert_eq!(artifact.installed_bytes(), bytes);
        assert_eq!(artifact.sha256(), sha256);
        assert_eq!(catalogue.artifact(artifact.key()), Some(*artifact));
    }
    assert_eq!(
        files
            .iter()
            .map(|artifact| artifact.installed_bytes())
            .sum::<u64>(),
        33_512_032_704
    );
    assert!(!release.is_manageable());
    assert!(!release.is_integrated());
    assert!(release.is_recommended(ModelPlatform::AppleSilicon));
    assert!(!release.is_recommended(ModelPlatform::Other));
    assert_eq!(release.display_name(), "Qwen4 35B-A3B · GGUF");
    assert_eq!(release.defaults().context_tokens(), 32_768);
    assert_eq!(release.capabilities().context_limit_tokens(), 1_048_576);
    Ok(())
}

#[test]
fn schema_upgrade_preserves_existing_releases_and_refuses_downgrade() -> Result<(), Box<dyn Error>>
{
    let mut legacy = document()?;
    legacy["schemaVersion"] = json!(4);
    assert!(matches!(
        ModelCatalogue::parse_json(&legacy.to_string()),
        Err(CatalogueError::InvalidField {
            field: "multipart",
            ..
        })
    ));
    legacy["models"]
        .as_array_mut()
        .ok_or("missing models")?
        .pop();
    let legacy = ModelCatalogue::parse_json(&legacy.to_string())?;
    let current = bundled_catalogue()?;
    assert_eq!(legacy.schema_version(), 4);
    assert!(
        legacy.models().iter().eq(current
            .models()
            .iter()
            .filter(|model| model.multipart().is_none()))
    );
    assert!(
        legacy
            .models()
            .iter()
            .all(|model| model.weight_artifacts().count() == 1)
    );
    Ok(())
}

#[test]
fn malformed_multipart_membership_and_provenance_fail_closed() -> Result<(), Box<dyn Error>> {
    let valid = document()?;
    let valid_release = &valid["models"][2];
    let glimmer: Value =
        serde_json::from_str(include_str!("../../../catalogue/glimmer-staging.json"))?;
    let shards = valid_release["multipart"]["additionalShards"]
        .as_array()
        .ok_or("missing shards")?;
    for (pointer, value) in [
        ("/multipart/shardCount", json!(9)),
        ("/multipart/additionalShards", json!([shards[0]])),
        ("/multipart/additionalShards", json!([shards[1], shards[0]])),
        ("/multipart/additionalShards", json!([shards[0], shards[0]])),
        (
            "/multipart/additionalShards",
            json!([shards[0], shards[1], shards[1]]),
        ),
        (
            "/multipart/additionalShards/0/id",
            valid_release["artifact"]["id"].clone(),
        ),
        (
            "/multipart/additionalShards/0/sha256",
            valid_release["artifact"]["sha256"].clone(),
        ),
        ("/multipart/additionalShards/0/downloadBytes", json!(1)),
        (
            "/multipart/additionalShards/0/fileName",
            json!("Qwen4-35B-A3B-Q4_K_M-00002-of-00004.gguf"),
        ),
        (
            "/multipart/additionalShards/0/downloadUrl",
            json!(
                "https://huggingface.co/ggml-org/Qwen4-35B-A3B-GGUF/resolve/main/Qwen4-35B-A3B-Q4_K_M-00002-of-00003.gguf"
            ),
        ),
        ("/multipart/sourceRepository", json!("another/model")),
        ("/multipart/sourceRevision", json!("main")),
        ("/multipart/tokenizerSha256", json!("unpinned")),
        ("/multipart/adapter", json!("glimmer")),
        ("/multipart/runtimePatchSha256", json!("unpinned")),
        ("/backend/compatibilityVersion", json!("latest")),
        ("/companions", json!([])),
        (
            "/companions",
            json!([
                valid_release["companions"][0],
                glimmer["models"][0]["companions"][1]
            ]),
        ),
        ("/companions/0/required", json!(false)),
        (
            "/companions/0/fileName",
            json!("mmproj-unrelated-Q8_0.gguf"),
        ),
        (
            "/companions/0/downloadUrl",
            json!("https://example.com/mmproj-Qwen4-35B-A3B-Q8_0.gguf"),
        ),
        ("/integrationStatus", json!("integrated")),
    ] {
        let mut bad = valid.clone();
        *bad["models"][2]
            .pointer_mut(pointer)
            .ok_or("missing test field")? = value;
        assert!(
            ModelCatalogue::parse_json(&bad.to_string()).is_err(),
            "accepted {pointer}"
        );
    }
    let mut header_only = valid;
    header_only["models"][2]
        .as_object_mut()
        .ok_or("missing model")?
        .remove("multipart");
    assert!(matches!(
        ModelCatalogue::parse_json(&header_only.to_string()),
        Err(CatalogueError::InvalidField {
            field: "multipart",
            ..
        })
    ));
    Ok(())
}
