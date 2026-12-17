use super::lifecycle::{decode_default_model, resolve_new_conversation_selection};
use ipc_types::ModelSelection;

#[test]
fn legacy_qwen38_default_can_follow_the_recommendation_but_explicit_choices_stay_pinned()
-> Result<(), Box<dyn std::error::Error>> {
    let qwen38 = ModelSelection {
        model_id: "qwen/qwen3.8-27b".into(),
        model_version: "gguf".into(),
    };
    let explicit = serde_json::json!({"explicitModel": qwen38});
    assert_eq!(
        decode_default_model(&serde_json::to_string(&qwen38)?)?,
        None
    );
    assert_eq!(decode_default_model(&explicit.to_string())?, Some(qwen38));
    Ok(())
}

#[test]
fn installed_platform_preference_never_overwrites_an_explicit_choice() {
    let gguf = ModelSelection {
        model_id: "qwen/qwen3.8-27b".to_owned(),
        model_version: "gguf".to_owned(),
    };
    let mlx = ModelSelection {
        model_id: "qwen/qwen3.8-27b-mlx".to_owned(),
        model_version: "mlx".to_owned(),
    };
    let qwen4 = ModelSelection {
        model_id: "qwen/qwen4-35b-a3b".to_owned(),
        model_version: "qwen4".to_owned(),
    };
    let candidates = vec![
        (gguf.clone(), true),
        (mlx.clone(), true),
        (qwen4.clone(), true),
    ];
    let preferred = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        &qwen4
    } else {
        &gguf
    };
    assert_eq!(
        resolve_new_conversation_selection(None, &candidates).as_ref(),
        Some(preferred)
    );
    assert_eq!(
        resolve_new_conversation_selection(Some(&gguf), &candidates),
        Some(gguf.clone())
    );
    assert_eq!(
        resolve_new_conversation_selection(Some(&mlx), &candidates),
        Some(mlx.clone())
    );
    // Normal-mode candidates exclude MLX, even when its preference is saved.
    assert_eq!(
        resolve_new_conversation_selection(Some(&mlx), &[(gguf.clone(), true)]),
        Some(gguf.clone())
    );
    assert_eq!(
        resolve_new_conversation_selection(
            None,
            &[(gguf.clone(), true), (mlx, true), (qwen4, false)]
        ),
        Some(gguf)
    );
}
