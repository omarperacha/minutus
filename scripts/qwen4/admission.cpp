#include "admission.h"
#include "prompt.h"
#include "transport.h"

#include "mtmd-helper.h"

#include <algorithm>
#include <array>
#include <stdexcept>

namespace qw4 {
namespace {

constexpr size_t max_prompt_bytes = 4 * 1024 * 1024;
constexpr size_t max_images = 4;
constexpr size_t max_png_bytes = 20 * 1024 * 1024;
constexpr size_t max_json_depth = 64;
constexpr size_t max_json_events = 262144;
using Bitmap = std::unique_ptr<mtmd_bitmap, decltype(&mtmd_bitmap_free)>;

uint32_t read_word() {
    std::array<uint8_t, 4> bytes{};
    read_exact(bytes.data(), bytes.size());
    return read_u32(bytes.data());
}

Json read_prompt(size_t size) {
    std::string bytes(size, '\0');
    read_exact(bytes.data(), bytes.size());
    size_t events = 0;
    return Json::parse(bytes, [&](int depth, Json::parse_event_t, Json &) {
        if (static_cast<size_t>(depth) > max_json_depth || ++events > max_json_events) {
            throw std::invalid_argument("chat JSON exceeds structural limits");
        }
        return true;
    });
}

uint32_t png_word(const uint8_t * bytes) {
    return (uint32_t{bytes[0]} << 24) | (uint32_t{bytes[1]} << 16)
        | (uint32_t{bytes[2]} << 8) | bytes[3];
}

Bitmap read_image(mtmd_context * projector) {
    constexpr std::array<uint8_t, 16> png_header{
        0x89, 'P', 'N', 'G', '\r', '\n', 0x1a, '\n', 0, 0, 0, 13, 'I', 'H', 'D', 'R',
    };
    const auto size = read_word();
    if (size < 33 || size > max_png_bytes) {
        throw std::invalid_argument("invalid normalised image size");
    }
    std::vector<uint8_t> bytes(size);
    read_exact(bytes.data(), bytes.size());
    const auto width = png_word(bytes.data() + 16);
    const auto height = png_word(bytes.data() + 20);
    if (!std::equal(png_header.begin(), png_header.end(), bytes.begin())
        || width == 0 || height == 0 || width > 2048 || height > 2048
        || width * height > 4000000) {
        throw std::invalid_argument("invalid normalised PNG");
    }
    const auto decoded = mtmd_helper_bitmap_init_from_buf(
        projector, bytes.data(), bytes.size(), false, mtmd_helper_init_opt_default());
    Bitmap bitmap(decoded.bitmap, mtmd_bitmap_free);
    const std::unique_ptr<mtmd_helper_video, decltype(&mtmd_helper_video_free)>
        video(decoded.video_ctx, mtmd_helper_video_free);
    if (decoded.video_ctx || !bitmap || mtmd_bitmap_is_audio(bitmap.get())
        || mtmd_bitmap_get_nx(bitmap.get()) != width || mtmd_bitmap_get_ny(bitmap.get()) != height) {
        throw std::invalid_argument("cannot decode normalised PNG");
    }
    return bitmap;
}

Chunks make_chunks(mtmd_context * projector, const Json & request, const std::vector<Bitmap> & images) {
    const auto segments = render_prompt(request);
    std::vector<mtmd_input_text> text(segments.size());
    std::vector<mtmd_input_part> parts(segments.size());
    std::vector<const mtmd_input_part *> ordered;
    ordered.reserve(segments.size());
    size_t used_images = 0;
    for (size_t i = 0; i < segments.size(); ++i) {
        const auto & segment = segments[i];
        if (segment.kind == PromptPartKind::image) {
            if (segment.image_index >= images.size()) {
                throw std::invalid_argument("missing prompt image");
            }
            parts[i] = {nullptr, images[segment.image_index].get()};
            ++used_images;
        } else {
            text[i] = {segment.text.data(), segment.text.size(), false,
                       segment.kind == PromptPartKind::protocol};
            parts[i] = {&text[i], nullptr};
        }
        ordered.push_back(&parts[i]);
    }
    Chunks chunks(mtmd_input_chunks_init(), mtmd_input_chunks_free);
    if (used_images != images.size() || !chunks
        || mtmd_tokenize_from_parts(projector, chunks.get(), ordered.data(), ordered.size(), false) != 0) {
        throw std::invalid_argument("cannot prepare typed prompt");
    }
    return chunks;
}

} // namespace

AdmittedChat admit_chat(mtmd_context * projector, uint32_t id, uint32_t output_limit) {
    const auto size = read_word();
    const auto image_count = read_word();
    if (size == 0 || size > max_prompt_bytes || image_count > max_images) {
        throw std::invalid_argument("invalid chat request size");
    }
    const auto request = read_prompt(size);
    std::vector<Bitmap> images;
    for (uint32_t i = 0; i < image_count; ++i) {
        images.push_back(read_image(projector));
    }
    auto chunks = make_chunks(projector, request, images);
    const auto tokens = mtmd_helper_get_n_tokens(chunks.get());
    const auto positions = mtmd_helper_get_n_pos(chunks.get());
    const auto budget = context_tokens - output_limit;
    if (tokens == 0 || tokens > budget || positions <= 0 || static_cast<uint32_t>(positions) > budget) {
        emit(Event::Rejected, id);
        return {};
    }
    std::array<uint8_t, 8> counts{};
    put_u32(counts.data(), static_cast<uint32_t>(tokens));
    put_u32(counts.data() + 4, static_cast<uint32_t>(positions));
    emit(Event::Admitted, id, counts.data(), counts.size());

    // Only this request can consume the admitted chunks. Neither prompt data nor
    // limits can be supplied again when the host accepts the receipt.
    uint8_t command{};
    read_exact(&command, 1);
    if (command != 3 || read_word() != id) {
        throw std::invalid_argument("invalid admission acceptance");
    }
    return {std::move(chunks), request.value("reasoning_effort", "high") != "off"};
}

llama_pos evaluate_chat(mtmd_context * projector, llama_context * context,
                        const Chunks & chunks, uint32_t batch_tokens) {
    llama_pos position = 0;
    if (mtmd_helper_eval_chunks(projector, context, chunks.get(), 0, 0, batch_tokens, true, &position) != 0
        || position != mtmd_helper_get_n_pos(chunks.get())) {
        throw std::runtime_error("evaluated positions differ from admission");
    }
    return position;
}

} // namespace qw4
