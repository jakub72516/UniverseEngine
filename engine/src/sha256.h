#pragma once

#include <array>
#include <cstddef>
#include <cstdint>
#include <string>

namespace ue {

class Sha256 {
public:
    static constexpr std::size_t kDigestBytes = 32;

    Sha256();
    void update(const void* data, std::size_t len);
    void update(const std::string& text);
    std::array<uint8_t, kDigestBytes> finish();

private:
    void transform(const uint8_t block[64]);

    std::array<uint32_t, 8> state_;
    std::array<uint8_t, 64> buffer_{};
    std::size_t buffer_len_ = 0;
    uint64_t total_len_ = 0;
    bool finished_ = false;
};

std::array<uint8_t, Sha256::kDigestBytes> sha256(const void* data, std::size_t len);
std::string to_hex(const uint8_t* data, std::size_t len);

} // namespace ue
