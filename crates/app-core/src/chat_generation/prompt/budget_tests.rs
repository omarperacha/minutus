//! Output capacity changes must preserve the selected reasoning policy.
use super::*;

#[test]
fn default_qwen4_doubles_output_without_increasing_reasoning() {
    for (profile, reasoning, output) in [
        (ExecutionProfile::Latency, 256, 2_048),
        (ExecutionProfile::Balanced, 512, 4_096),
        (ExecutionProfile::Deep, 1_024, 8_192),
    ] {
        let decision = ExecutionProfileDecision {
            profile,
            work: agent_core::ExecutionWorkKind::Evidence,
            policy_version: agent_core::EXECUTION_PROFILE_POLICY_VERSION,
            bounded_action: false,
            bulk_arguments: false,
        };
        for context in [32_768, 65_536, 131_072, 262_144, 524_288, 1_048_576] {
            let (budget, _, strength) = ChatPromptScope::default().prompt_budget(
                None,
                decision,
                (ModelAdapterKind::Qwen4Native, context),
                8_192,
            );
            assert_eq!(budget.output_tokens, output);
            assert_eq!(budget.reasoning_reserve_tokens, reasoning);
            assert_eq!(
                strength,
                provider_reasoning_strength(ModelAdapterKind::Qwen4Native, decision)
            );
        }
        let (legacy, _) = selected_round_budget(
            None,
            decision,
            8_192,
            false,
            (ModelAdapterKind::QwenNative, 32_768),
        );
        assert_eq!(
            legacy.reasoning_reserve_tokens,
            profile.reasoning_reserve(8_192)
        );
        let (small, _) = selected_round_budget(
            None,
            decision,
            4_096,
            false,
            (ModelAdapterKind::Qwen4Native, 16_384),
        );
        assert_eq!(small.reasoning_reserve_tokens, reasoning);
    }
}

#[test]
fn final_answers_and_bulk_arguments_retain_more_output_but_not_more_reasoning() {
    for work in [
        agent_core::ExecutionWorkKind::FinalResponse,
        agent_core::ExecutionWorkKind::Mutation,
    ] {
        let decision = ExecutionProfileDecision {
            profile: ExecutionProfile::Latency,
            work,
            policy_version: agent_core::EXECUTION_PROFILE_POLICY_VERSION,
            bounded_action: false,
            bulk_arguments: work == agent_core::ExecutionWorkKind::Mutation,
        };
        let (budget, _) = selected_round_budget(
            None,
            decision,
            8_192,
            false,
            (ModelAdapterKind::Qwen4Native, 32_768),
        );
        assert_eq!(
            budget.output_tokens,
            if decision.bulk_arguments {
                4_096
            } else {
                6_144
            }
        );
        assert_eq!(budget.reasoning_reserve_tokens, 256);
    }
}

#[test]
fn only_qwen4_quick_caps_bulk_arguments_at_4096() {
    for (adapter, profile, expected) in [
        (
            ModelAdapterKind::Qwen4Native,
            ExecutionProfile::Latency,
            4_096,
        ),
        (
            ModelAdapterKind::Qwen4Native,
            ExecutionProfile::Balanced,
            8_192,
        ),
        (ModelAdapterKind::Qwen4Native, ExecutionProfile::Deep, 8_192),
        (
            ModelAdapterKind::QwenNative,
            ExecutionProfile::Latency,
            8_192,
        ),
    ] {
        let decision = ExecutionProfileDecision {
            profile,
            work: agent_core::ExecutionWorkKind::Mutation,
            policy_version: agent_core::EXECUTION_PROFILE_POLICY_VERSION,
            bounded_action: false,
            bulk_arguments: true,
        };
        for context in [32_768, 65_536, 1_048_576] {
            let (budget, _) =
                selected_round_budget(None, decision, 8_192, false, (adapter, context));
            assert_eq!(budget.profile_output_tokens, expected);
            assert_eq!(budget.output_tokens, expected);
        }
    }
}

#[test]
fn quick_qwen4_guidance_reserves_output_for_the_structured_action() {
    let mut tail = Vec::new();
    append_output_guidance(&mut tail, Some(4_096), true);
    assert!(tail[0].contains("4096 output tokens total"));
    assert!(tail[0].contains("256 tokens"));
    assert!(tail[0].contains("artefact contents directly in structured arguments"));
}

#[test]
fn answer_only_recovery_has_a_separate_budget_across_capacity_and_effort() {
    for (context, ceiling) in [(16_384, 4_096), (32_768, 8_192), (1_048_576, 8_192)] {
        for profile in [
            ExecutionProfile::Latency,
            ExecutionProfile::Balanced,
            ExecutionProfile::Deep,
        ] {
            let scope = ChatPromptScope {
                answer_only_recovery: true,
                ..ChatPromptScope::default()
            };
            let (budget, reserve, strength) = scope.prompt_budget(
                None,
                ExecutionProfileDecision {
                    profile,
                    work: agent_core::ExecutionWorkKind::FinalResponse,
                    policy_version: agent_core::EXECUTION_PROFILE_POLICY_VERSION,
                    bounded_action: false,
                    bulk_arguments: false,
                },
                (ModelAdapterKind::Qwen4Native, context),
                ceiling,
            );
            assert_eq!(budget.output_tokens, 4_096);
            assert_eq!(reserve, 4_096);
            assert_eq!(budget.reasoning_reserve_tokens, 0);
            assert_eq!(strength, ReasoningStrength::Disabled);
        }
    }
}
