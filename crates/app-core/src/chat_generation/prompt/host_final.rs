//! Exact output-only admission for a bounded report already composed by the host.
use super::{
    AppCore, AppCoreError, ChatActivityLease, Conversation, ExecutionProfileDecision,
    GenerationBinding, product_output_tokens, selected_round_budget, working_context,
};

impl AppCore {
    /// Checks a host report against the ordinary selected final-answer budget.
    ///
    /// This neither assembles a prompt nor starts inference. A missing/stale
    /// model or tokenizer rejects admission so the caller can use normal chat.
    /// It does not establish that the reported task succeeded.
    ///
    /// # Errors
    /// Returns an error when the binding, ledger or exact tokenizer is unavailable.
    pub fn admit_host_final_report(
        &self,
        conversation: &Conversation,
        selected_profile: (&GenerationBinding, u32, bool),
        text: &str,
        decision: ExecutionProfileDecision,
        request: (&str, &ChatActivityLease),
    ) -> Result<bool, AppCoreError> {
        if decision.work != agent_core::ExecutionWorkKind::FinalResponse {
            return Ok(false);
        }
        if text.trim().is_empty() || text.len() > 8 * 1024 || request.1.is_cancelled() {
            return Ok(false);
        }
        let (binding, context_tokens, extended_output) = selected_profile;
        let selection = self.conversation_model(&conversation.id)?;
        if !selection.is_some_and(|selection| {
            selection.model_id == binding.model_id()
                && selection.model_version == binding.model_version()
        }) {
            return Ok(false);
        }
        #[cfg(unix)]
        let model = if binding.adapter() == model_runtime::ModelAdapterKind::Qwen4Native {
            self.qwen4_model_for_binding(binding, context_tokens)?
        } else {
            self.model_for_binding(binding)?
        };
        #[cfg(not(unix))]
        let model = {
            let _ = context_tokens;
            self.model_for_binding(binding)?
        };
        let maximum_output = if extended_output {
            #[cfg(unix)]
            if binding.adapter() == model_runtime::ModelAdapterKind::Qwen4Native
                && model_runtime::qwen4::supports_extended_output(context_tokens)
            {
                model_runtime::qwen4::QWEN4_EXTENDED_OUTPUT_TOKENS
            } else {
                return Ok(false);
            }
            #[cfg(not(unix))]
            return Ok(false);
        } else {
            #[cfg(unix)]
            if binding.adapter() == model_runtime::ModelAdapterKind::Qwen4Native {
                model_runtime::qwen4::default_output_tokens(context_tokens)
            } else {
                product_output_tokens(model)
            }
            #[cfg(not(unix))]
            product_output_tokens(model)
        };
        let ledger = working_context::semantic::fresh_ledger(self, conversation)?;
        let (budget, _) = selected_round_budget(
            ledger.as_ref(),
            decision,
            maximum_output,
            false,
            (binding.adapter(), context_tokens),
        );
        #[cfg(unix)]
        if binding.adapter() == model_runtime::ModelAdapterKind::Qwen4Native {
            return Ok(self.count_qwen4_output(model.key(), request, text)? <= budget.output_tokens);
        }
        let tokens = self.exact_generated_text_tokens(binding, text)?;
        Ok(tokens <= u64::from(budget.output_tokens))
    }
}
