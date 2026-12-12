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
            None,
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
            None,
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
            None,
            (ModelAdapterKind::Qwen4Native, 32_768),
        );
        assert_eq!(
            budget.output_tokens,
            if decision.bulk_arguments {
                8_192
            } else {
                6_144
            }
        );
        assert_eq!(budget.reasoning_reserve_tokens, 256);
        let (recovery, _) = selected_round_budget(
            None,
            decision,
            8_192,
            Some(1_024),
            (ModelAdapterKind::Qwen4Native, 32_768),
        );
        assert_eq!(recovery.output_tokens, 1_024);
        assert_eq!(recovery.reasoning_reserve_tokens, 256);
    }
}
