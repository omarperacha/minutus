#include "prefix.h"

#include <algorithm>
#include <iterator>
#include <stdexcept>
#include <utility>

namespace qw4 {
namespace {

constexpr llama_token image_position = -1;
constexpr size_t max_checkpoints = 3;
constexpr size_t max_checkpoint_bytes = 80 * 1024 * 1024;
constexpr llama_pos checkpoint_interval = 2048;
constexpr llama_pos min_checkpoint_interval = 512;
constexpr auto state_flags = LLAMA_STATE_SEQ_FLAGS_PARTIAL_ONLY;

} // namespace

bool PromptImage::operator==(const PromptImage & other) const {
    return position == other.position && positions == other.positions
        && tokens == other.tokens && id == other.id;
}

PromptPrefix::PromptPrefix(const mtmd_input_chunks * chunks) {
    for (size_t i = 0; i < mtmd_input_chunks_size(chunks); ++i) {
        const auto * chunk = mtmd_input_chunks_get(chunks, i);
        if (mtmd_input_chunk_get_type(chunk) == MTMD_INPUT_CHUNK_TYPE_TEXT) {
            size_t count = 0;
            const auto * tokens = mtmd_input_chunk_get_tokens_text(chunk, &count);
            if (count != 0) {
                positions_.insert(positions_.end(), tokens, tokens + count);
            }
        } else {
            const auto * id = mtmd_input_chunk_get_id(chunk);
            const auto count = mtmd_input_chunk_get_n_pos(chunk);
            if (!id || *id == '\0' || count <= 0) {
                throw std::runtime_error("missing native image identity");
            }
            images_.push_back({static_cast<llama_pos>(positions_.size()), count,
                               mtmd_input_chunk_get_n_tokens(chunk), id});
            positions_.insert(positions_.end(), count, image_position);
        }
    }
}

llama_pos PromptPrefix::shared_with(const PromptPrefix & other) const {
    const auto result = std::mismatch(positions_.begin(), positions_.end(),
                                      other.positions_.begin(), other.positions_.end());
    auto shared = static_cast<llama_pos>(result.first - positions_.begin());
    const auto images = std::mismatch(images_.begin(), images_.end(),
                                      other.images_.begin(), other.images_.end());
    if (images.first != images_.end()) {
        shared = std::min(shared, images.first->position);
    }
    if (images.second != other.images_.end()) {
        shared = std::min(shared, images.second->position);
    }
    // Even a fully matching prompt needs a fresh row of final logits.
    return std::min(shared, static_cast<llama_pos>(other.positions_.size()) - 1);
}

uint32_t PromptPrefix::token_count(llama_pos position) const {
    auto tokens = static_cast<uint32_t>(position);
    for (const auto & image : images_) {
        if (image.position >= position) {
            break;
        }
        tokens -= static_cast<uint32_t>(image.positions);
        tokens += static_cast<uint32_t>(image.tokens);
    }
    return tokens;
}

llama_pos PrefixCache::begin(llama_context * context, PromptPrefix prompt) {
    const auto shared = prompt_.shared_with(prompt);
    prompt_ = std::move(prompt);
    while (!checkpoints_.empty() && checkpoints_.back().position > shared) {
        checkpoints_.pop_back();
    }
    auto * memory = llama_get_memory(context);
    if (!checkpoints_.empty()) {
        const auto & checkpoint = checkpoints_.back();
        const auto restored = llama_state_seq_set_data_ext(
            context, checkpoint.state.data(), checkpoint.state.size(), 0, state_flags);
        if (restored == checkpoint.state.size()
            && llama_memory_seq_rm(memory, 0, checkpoint.position, -1)) {
            return checkpoint.position;
        }
    }
    checkpoints_.clear();
    llama_memory_clear(memory, true);
    return 0;
}

void PrefixCache::save(llama_context * context, llama_pos position, bool near_end) {
    const auto last = checkpoints_.empty() ? 0 : checkpoints_.back().position;
    const auto interval = near_end || checkpoints_.empty() ? min_checkpoint_interval : checkpoint_interval;
    if (position - last < interval) {
        return;
    }
    const auto size = llama_state_seq_get_size_ext(context, 0, state_flags);
    if (size == 0 || size > max_checkpoint_bytes) {
        return;
    }
    if (checkpoints_.size() == max_checkpoints) {
        checkpoints_.erase(std::next(checkpoints_.begin()));
    }
    Checkpoint checkpoint{position, std::vector<uint8_t>(size)};
    if (llama_state_seq_get_data_ext(context, checkpoint.state.data(), size, 0, state_flags) == size) {
        checkpoints_.push_back(std::move(checkpoint));
    }
}

uint32_t PrefixCache::token_count(llama_pos position) const {
    return prompt_.token_count(position);
}

void PrefixCache::reset() {
    checkpoints_.clear();
    prompt_ = PromptPrefix{};
}

} // namespace qw4
