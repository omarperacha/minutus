#pragma once

#include "llama.h"

#include <nlohmann/json.hpp>
#include <string>
#include <vector>

namespace qw4 {

using Json = nlohmann::ordered_json;

enum class PromptPartKind { protocol, data, image };

struct PromptPart {
    PromptPartKind kind;
    std::string text;
};

struct PreparedPrompt {
    std::vector<llama_token> tokens;
    std::string rendered;
};

std::vector<PromptPart> render_prompt(const Json & request);
PreparedPrompt prepare_prompt(const llama_vocab * vocab, const Json & request, size_t context_tokens);

} // namespace qw4
