#include "prompt.h"

#include <algorithm>
#include <array>
#include <charconv>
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

// Match the reference's shortest round-trip decimal and its fixed-point range.
void append_reference_float(std::string & output, double value) {
    std::array<char, 32> bytes{};
    const auto result = std::to_chars(bytes.data(), bytes.data() + bytes.size(), value,
                                      std::chars_format::scientific);
    if (result.ec != std::errc{}) {
        throw std::runtime_error("cannot serialise prompt number");
    }
    const std::string number(bytes.data(), result.ptr);
    const auto separator = number.find('e');
    const int exponent = std::stoi(number.substr(separator + 1));
    if (exponent < -4 || exponent >= 16) {
        output += number;
        return;
    }
    const bool negative = number.front() == '-';
    if (negative) {
        output.push_back('-');
    }
    auto digits = number.substr(negative, separator - negative);
    digits.erase(std::remove(digits.begin(), digits.end(), '.'), digits.end());
    if (exponent < 0) {
        output += "0.";
        output.append(-exponent - 1, '0');
        output += digits;
    } else {
        const size_t point = exponent + 1;
        if (point >= digits.size()) {
            output += digits;
            output.append(point - digits.size(), '0');
            output += ".0";
        } else {
            output.append(digits, 0, point);
            output.push_back('.');
            output.append(digits, point);
        }
    }
}

void append_reference_json(std::string & output, const Json & value) {
    if (value.is_number_float()) {
        append_reference_float(output, value.get<double>());
    } else if (value.is_structured()) {
        const bool object = value.is_object();
        output.push_back(object ? '{' : '[');
        for (auto item = value.begin(); item != value.end(); ++item) {
            if (item != value.begin()) {
                output += ", ";
            }
            if (object) {
                output += Json(item.key()).dump();
                output += ": ";
            }
            append_reference_json(output, *item);
        }
        output.push_back(object ? '}' : ']');
    } else {
        output += value.dump();
    }
}

std::string reference_json(const Json & value) {
    std::string output;
    append_reference_json(output, value);
    return output;
}

std::string argument_text(const Json & value) {
    return value.is_string() ? value.get<std::string>() : reference_json(value);
}

// The publisher trims Python Unicode whitespace at historical assistant boundaries.
bool is_space(uint32_t codepoint) {
    return (codepoint >= 0x09 && codepoint <= 0x0d)
        || (codepoint >= 0x1c && codepoint <= 0x20)
        || codepoint == 0x85 || codepoint == 0xa0 || codepoint == 0x1680
        || (codepoint >= 0x2000 && codepoint <= 0x200a)
        || codepoint == 0x2028 || codepoint == 0x2029 || codepoint == 0x202f
        || codepoint == 0x205f || codepoint == 0x3000;
}

bool continuation(unsigned char byte) {
    return (byte & 0xc0) == 0x80;
}

// JSON parsing already validates UTF-8. Decode only the character at a trim boundary.
bool whitespace(const std::string & text, size_t offset, size_t & next) {
    const auto lead = static_cast<unsigned char>(text[offset]);
    const auto mask = lead < 0x80 ? 0x7f : lead < 0xe0 ? 0x1f : lead < 0xf0 ? 0x0f : 0x07;
    uint32_t codepoint = lead & mask;
    next = offset + 1;
    while (next < text.size() && continuation(text[next])) {
        codepoint = (codepoint << 6) | (text[next++] & 0x3f);
    }
    return is_space(codepoint);
}

void trim_left(std::string & text) {
    size_t first = 0;
    size_t next = 0;
    while (first < text.size() && whitespace(text, first, next)) {
        first = next;
    }
    text.erase(0, first);
}

void trim_right(std::string & text) {
    size_t end = text.size();
    while (end > 0) {
        size_t first = end - 1;
        while (first > 0 && continuation(text[first])) {
            --first;
        }
        size_t next = 0;
        if (!whitespace(text, first, next)) {
            break;
        }
        end = first;
    }
    text.resize(end);
}

bool image_part(const Json & part) {
    return part.is_object() && (part.value("type", "") == "image" || part.value("type", "") == "image_url");
}

size_t image_count(const Json & content) {
    return content.is_array() ? std::count_if(content.begin(), content.end(), image_part) : 0;
}

Segments content_parts(const Json & content, bool allow_images = false, size_t image_index = 0) {
    Segments parts;
    if (content.is_string()) {
        data(parts, content.get<std::string>());
    } else if (content.is_array()) {
        for (const auto & part : content) {
            if (part.is_string()) {
                data(parts, part.get<std::string>());
            } else if (part.is_object() && part.value("type", "") == "text") {
                data(parts, part.at("text").get<std::string>());
            } else if (part.is_object() && part.value("type", "") == "json") {
                data(parts, argument_text(part.at("value")));
            } else if (allow_images && image_part(part)) {
                parts.push_back({PromptPartKind::image, {}, image_index++});
            } else {
                throw std::runtime_error("unsupported prompt part");
            }
        }
    } else if (!content.is_null()) {
        data(parts, argument_text(content));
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
        trim_left(part.text);
        if (!part.text.empty()) {
            break;
        }
    }
    for (auto part = parts.rbegin(); part != parts.rend(); ++part) {
        if (part->kind != PromptPartKind::data) {
            break;
        }
        trim_right(part->text);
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

void render_message(Segments & segments, const Json & message, size_t image_index) {
    auto role = message.at("role").get<std::string>();
    if (role == "developer") {
        role = "system";
    }
    if (role != "user" && role != "assistant" && role != "system" && role != "tool") {
        throw std::runtime_error("unsupported message role");
    }
    protocol(segments, "<|im_start|>" + role + "\n");
    auto parts = content_parts(message.value("content", Json{}), true, image_index);
    if (role == "assistant") {
        auto reasoning = content_parts(message.value("reasoning_content", message.value("reasoning", Json{})));
        std::string reason;
        for (const auto & part : reasoning) {
            reason += part.text;
        }
        protocol(segments, "<think>");
        trim_left(reason);
        trim_right(reason);
        data(segments, std::move(reason));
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
                         const std::vector<std::string> & call_order,
                         const std::vector<size_t> & image_offsets) {
    std::vector<size_t> ordered;
    for (size_t index = begin; index < end; ++index) {
        ordered.push_back(index);
    }
    const auto rank = [&](size_t index) {
        const auto id = messages[index].value("tool_call_id", "");
        return id.empty() ? call_order.end() : std::find(call_order.begin(), call_order.end(), id);
    };
    if (std::all_of(ordered.begin(), ordered.end(), [&](size_t index) {
            return rank(index) != call_order.end();
        })) {
        std::stable_sort(ordered.begin(), ordered.end(), [&](size_t left, size_t right) {
            return rank(left) < rank(right);
        });
    }
    for (const size_t index : ordered) {
        render_message(segments, messages[index], image_offsets[index]);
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

    // Tool results can be reordered, while their image bytes arrive in host order.
    std::vector<size_t> image_offsets;
    size_t next_image = 0;
    for (const auto & message : messages) {
        image_offsets.push_back(next_image);
        next_image += image_count(message.value("content", Json{}));
    }
    std::vector<std::string> call_order;
    for (size_t index = 0; index < messages.size();) {
        const auto & message = messages[index];
        const auto & role = message.at("role");
        if (role == "tool") {
            size_t end = index + 1;
            while (end < messages.size() && messages[end].at("role") == "tool") {
                ++end;
            }
            render_tool_results(segments, messages, index, end, call_order, image_offsets);
            index = end;
            continue;
        }
        render_message(segments, message, image_offsets[index]);
        if (role == "assistant") {
            call_order.clear();
            for (const auto & call : message.value("tool_calls", Json::array())) {
                call_order.push_back(call.value("id", ""));
            }
        }
        ++index;
    }

    if (request.value("add_generation_prompt", true)) {
        protocol(segments, "<|im_start|>assistant\n");
        protocol(segments, "<think>");
        if (effort == "off") {
            protocol(segments, "</think>");
        }
    }
    return segments;
}

PreparedPrompt prepare_prompt(const llama_vocab * vocab, const Json & request, size_t context_tokens) {
    return tokenize_prompt_parts(vocab, render_prompt(request), context_tokens);
}

PreparedPrompt tokenize_prompt_parts(const llama_vocab * vocab, const Segments & parts, size_t context_tokens) {
    PreparedPrompt prompt;
    for (const auto & segment : parts) {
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
