use std::sync::Arc;

use model_runtime::{GenerationBinding, PromptRenderRequest};

use crate::{
    ChatActivityLease, Conversation,
    models::{GlimmerPass, NativeCacheScope, NativeChatRequest},
};

/// A structured Glimmer prompt and its host-owned inference scope.
pub struct GlimmerPrompt {
    pub(super) request: PromptRenderRequest,
    activity: Option<Arc<ChatActivityLease>>,
    cache: Option<NativeCacheScope>,
}

impl GlimmerPrompt {
    /// Prepares a host-only standalone request without conversation residency.
    #[must_use]
    pub fn isolated(request: PromptRenderRequest) -> Self {
        Self::new(request, None, None)
    }

    pub(crate) fn new(
        request: PromptRenderRequest,
        activity: Option<&Arc<ChatActivityLease>>,
        conversation: Option<&Conversation>,
    ) -> Self {
        Self {
            request,
            activity: activity.cloned(),
            cache: conversation.map(NativeCacheScope::for_conversation),
        }
    }

    pub(super) fn pass<'a>(
        &'a self,
        id: &'a str,
        binding: &'a GenerationBinding,
        limits: (u32, u32),
    ) -> GlimmerPass<'a> {
        GlimmerPass {
            request: NativeChatRequest {
                id,
                activity: self.activity.as_deref(),
                cache: self.cache.as_ref(),
            },
            binding,
            limits,
        }
    }
}
