#pragma once

#include <array>
#include <cstddef>
#include <cstdint>
#include <string>

namespace qw4 {

constexpr uint8_t protocol_version = 3;
constexpr uint32_t context_tokens = 32768;
constexpr uint32_t max_output = 4096;
constexpr size_t max_piece = 32768;
constexpr uint32_t max_report_bytes = 8 * 1024;

enum class Event : uint8_t {
    Ready = 1, Prefill = 2, Prefilled = 3, Token = 4, Terminal = 5, Admitted = 6, Rejected = 7, Counted = 8,
};

class ModelFiles {
public:
    ModelFiles() = default;
    ModelFiles(const ModelFiles &) = delete;
    ModelFiles & operator=(const ModelFiles &) = delete;
    ~ModelFiles();
    void receive();
    std::string path(size_t position) const;

private:
    std::array<int, 4> descriptors_{-1, -1, -1, -1};
};

bool read_exact(void * target, size_t length, bool allow_eof = false);
uint32_t read_u32(const uint8_t * bytes);
void put_u32(uint8_t * bytes, uint32_t value);
void emit(Event event, uint32_t id, const uint8_t * payload = nullptr, uint32_t length = 0);
void watch_host();

} // namespace qw4
