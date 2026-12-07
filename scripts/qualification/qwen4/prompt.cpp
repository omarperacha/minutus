#include "prompt.h"

#include <algorithm>
#include <cctype>
#include <cstdint>
#include <limits>
#include <stdexcept>
#include <string>
#include <utility>

namespace qw4 {
namespace {

using Segments = std::vector<PromptPart>;

void protocol(Segments & segments, std::string text) {
    segments.push_back({PromptPartKind::protocol, std::move(text)});
}

void data(Segments & segments, std::string text) {
    if (!text.empty()) {
        segments.push_back({PromptPartKind::data, std::move(text)});
    }
}

// The reference serialises JSON with spaces after separators and preserves key
// order and Unicode. Walk the encoded JSON so punctuation inside strings stays intact.
std::string reference_json(const Json & value) {
    std::string output;
    bool in_string = false;
    bool escaped = false;
    for (const char ch : value.dump()) {
        output.push_back(ch);
        if (in_string) {
            if (escaped) {
                escaped = false;
            } else if (ch == '\\') {
                escaped = true;
            } else if (ch == '"') {
                in_string = false;
            }
        } else if (ch == '"') {
            in_string = true;
        } else if (ch == ':' || ch == ',') {
            output.push_back(' ');
        }
    }
    return output;
}

std::string argument_text(const Json & value) {
    return value.is_string() ? value.get<std::string>() : reference_json(value);
}

bool is_ascii_space(unsigned char ch) {
    return std::isspace(ch) != 0;
}

std::string trim(std::string text) {
    // Fixture slice: ASCII trim. Unicode trimming parity is a later corpus check.
    const auto first = std::find_if_not(text.begin(), text.end(), is_ascii_space);
    const auto last = std::find_if_not(text.rbegin(), text.rend(), is_ascii_space).base();
    return first < last ? std::string(first, last) : std::string{};
}

Segments content_parts(const Json & content, bool allow_images = false) {
    Segments parts;
    if (content.is_string()) {
        data(parts, content.get<std::string>());
    } else if (content.is_array()) {
        for (const auto & part : content) {
            if (part.is_string()) {
                data(parts, part.get<std::string>());
            } else if (part.is_object() && part.at("type") == "text") {
                data(parts, part.at("text").get<std::string>());
            } else if (allow_images && part.is_object() && part.at("type") == "image") {
                parts.push_back({PromptPartKind::image, {}});
            } else {
                throw std::runtime_error("unsupported prompt part");
            }
        }
    } else if (!content.is_null()) {
        throw std::runtime_error("invalid message content");
    }
    return parts;
}

void append(Segments & segments, Segments parts) {
    for (auto & part : parts) {
        segments.push_back(std::move(part));
    }
}

void trim_assistant_content(Segments & parts) {
    for (auto & part : parts) {
        if (part.kind != PromptPartKind::data) {
            break;
        }
        const auto first = std::find_if_not(part.text.begin(), part.text.end(), is_ascii_space);
        part.text.erase(part.text.begin(), first);
        if (!part.text.empty()) {
            break;
        }
    }
    for (auto part = parts.rbegin(); part != parts.rend(); ++part) {
        if (part->kind != PromptPartKind::data) {
            break;
        }
        const auto last = std::find_if_not(part->text.rbegin(), part->text.rend(), is_ascii_space).base();
        part->text.erase(last, part->text.end());
        if (!part->text.empty()) {
            break;
        }
    }
}

void render_tool_call(Segments & segments, const Json & call) {
    const auto & function = call.at("function");
    Json arguments = function.at("arguments");
    if (arguments.is_string()) {
        arguments = Json::parse(arguments.get<std::string>());
    }
    if (!arguments.is_object()) {
        throw std::runtime_error("tool call arguments must be an object");
    }
    std::string body = "<function=" + function.at("name").get<std::string>() + ">\n";
    for (const auto & item : arguments.items()) {
        body += "<parameter=" + item.key() + ">\n" + argument_text(item.value()) + "\n</parameter>\n";
    }
    body += "</function>\n";
    protocol(segments, "<tool_call>\n");
    data(segments, std::move(body));
    protocol(segments, "</tool_call>");
}

void render_tools(Segments & segments, const Json & tools) {
    protocol(segments,
        "# Tools\n\n"
        "You may call one or more functions to assist with the user query.\n\n"
        "You are provided with function signatures within <tools></tools> XML tags:\n<tools>\n");
    for (const auto & tool : tools) {
        data(segments, reference_json(tool));
        protocol(segments, "\n");
    }
    protocol(segments, "</tools>\n\nIf you choose to call a function, use exactly this format:\n");
    protocol(segments, "<tool_call>\n");
    data(segments,
        "<function={function-name}>\n"
        "<parameter={parameter-name}>\n"
        "{parameter-value}\n"
        "</parameter>\n"
        "</function>\n");
    protocol(segments, "</tool_call>");
}

void render_message(Segments & segments, const Json & message) {
    auto role = message.at("role").get<std::string>();
    if (role == "developer") {
        role = "system";
    }
    if (role != "user" && role != "assistant" && role != "system" && role != "tool") {
        throw std::runtime_error("unsupported message role");
    }
    protocol(segments, "<|im_start|>" + role + "\n");
    auto parts = content_parts(message.value("content", Json{}), true);
    if (role == "assistant") {
        auto reasoning = content_parts(message.value("reasoning_content", message.value("reasoning", Json{})));
        std::string reason;
        for (const auto & part : reasoning) {
            reason += part.text;
        }
        protocol(segments, "<think>");
        data(segments, trim(std::move(reason)));
        protocol(segments, "</think>");
        trim_assistant_content(parts);
        append(segments, std::move(parts));
        for (const auto & call : message.value("tool_calls", Json::array())) {
            render_tool_call(segments, call);
        }
        protocol(segments, "<|im_end|>");
        protocol(segments, "\n");
    } else {
        append(segments, std::move(parts));
        protocol(segments, role == "tool" ? "\n<|im_end|>\n" : "<|im_end|>\n");
    }
}

void render_tool_results(Segments & segments, const Json & messages, size_t begin, size_t end,
                         const std::vector<std::string> & call_order) {
    std::vector<size_t> ordered;
    for (size_t index = begin; index < end; ++index) {
        ordered.push_back(index);
    }
    const auto rank = [&](size_t index) {
        const auto id = messages[index].value("tool_call_id", "");
        return std::find(call_order.begin(), call_order.end(), id);
    };
    if (std::all_of(ordered.begin(), ordered.end(), [&](size_t index) {
            return rank(index) != call_order.end();
        })) {
        std::stable_sort(ordered.begin(), ordered.end(), [&](size_t left, size_t right) {
            return rank(left) < rank(right);
        });
    }
    for (const size_t index : ordered) {
        render_message(segments, messages[index]);
    }
}

} // namespace

std::vector<PromptPart> render_prompt(const Json & request) {
    const auto effort = request.value("reasoning_effort", "high");
    if (effort != "off" && effort != "low" && effort != "high" && effort != "xhigh") {
        throw std::runtime_error("invalid reasoning effort");
    }
    const auto & messages = request.at("messages");
    const auto tools = request.value("tools", Json::array());
    if (!messages.is_array() || !tools.is_array()) {
        throw std::runtime_error("invalid conversation");
    }

    Segments segments;
    protocol(segments, "<|im_start|>system\n");
    data(segments, "Reasoning effort is set to " + effort + ".");
    if (!tools.empty()) {
        protocol(segments, "\n\n");
        render_tools(segments, tools);
    }
    protocol(segments, "<|im_end|>\n");

    std::vector<std::string> call_order;
    for (size_t index = 0; index < messages.size();) {
        const auto & message = messages[index];
        const auto & role = message.at("role");
        if (role == "tool") {
            size_t end = index + 1;
            while (end < messages.size() && messages[end].at("role") == "tool") {
                ++end;
            }
            render_tool_results(segments, messages, index, end, call_order);
            index = end;
            continue;
        }
        render_message(segments, message);
        if (role == "assistant") {
            call_order.clear();
            for (const auto & call : message.value("tool_calls", Json::array())) {
                call_order.push_back(call.value("id", ""));
            }
        }
        ++index;
    }

    protocol(segments, "<|im_start|>assistant\n");
    protocol(segments, "<think>");
    if (effort == "off") {
        protocol(segments, "</think>");
    }
    return segments;
}

PreparedPrompt prepare_prompt(const llama_vocab * vocab, const Json & request, size_t context_tokens) {
    PreparedPrompt prompt;
    for (const auto & segment : render_prompt(request)) {
        if (segment.kind == PromptPartKind::image) {
            throw std::runtime_error("image requires multimodal prompt preparation");
        }
        if (segment.text.empty()) {
            continue;
        }
        if (segment.text.size() > static_cast<size_t>(std::numeric_limits<int32_t>::max())) {
            throw std::runtime_error("segment exceeds the native tokenizer limit");
        }
        const auto text_size = static_cast<int32_t>(segment.text.size());
        const bool allow_special = segment.kind == PromptPartKind::protocol;
        const auto count = -static_cast<int64_t>(llama_tokenize(vocab, segment.text.data(), text_size,
                                                               nullptr, 0, false, allow_special));
        if (count < 0 || count > std::numeric_limits<int32_t>::max()) {
            throw std::runtime_error("invalid native token count");
        }
        if (static_cast<size_t>(count) > context_tokens - prompt.tokens.size()) {
            throw std::length_error("prompt exceeds the context token limit");
        }
        const size_t offset = prompt.tokens.size();
        prompt.tokens.resize(offset + count);
        if (count > 0 && llama_tokenize(vocab, segment.text.data(), text_size, prompt.tokens.data() + offset,
                                        static_cast<int32_t>(count), false, allow_special) != count) {
            throw std::runtime_error("native tokenizer returned an inconsistent count");
        }
        prompt.rendered += segment.text;
    }
    return prompt;
}

} // namespace qw4
