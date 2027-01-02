// SeedDesk-written narrow bridge to the maintained system ZXing library.
// SPDX-License-Identifier: MIT
#include <ZXing/ReadBarcode.h>
#include <algorithm>
#include <cstdint>
#include <limits>
#include <memory>
#include <new>
#include <string>
#include <utility>

namespace {
using Results = decltype(ZXing::ReadBarcodes(std::declval<const ZXing::ImageView&>(),
                                           std::declval<const ZXing::ReaderOptions&>()));

// Whether the code was read. Since ZXing 2.3.0 isValid() also refuses a code that holds nothing,
// which is not an error: its format is known and no error is set.
bool wasRead(const Results::value_type& result)
{
    return result.format() != ZXing::BarcodeFormat::None && !result.error();
}

struct Answer
{
    Results results;
    // Clean pure-image alternatives for ordinary entries that were not read.
    Results pureResults;
    // The text sdqr_text gave out last; its view lasts until the next one or sdqr_free.
    std::string text;
};

const Results::value_type& resultAt(const Answer& answer, size_t index)
{
    const auto& ordinary = answer.results[index];
    if (!wasRead(ordinary) && index < answer.pureResults.size()) {
        return answer.pureResults[index];
    }
    return ordinary;
}
}

// Status: 0 success, 1 invalid args, 2 alloc, 3 decode error; C++ owns memory until sdqr_free,
// views lack NUL.
extern "C" int sdqr_decode(const uint8_t* pixels, size_t length, int width, int height,
                           void** answer) noexcept
{
    if (!answer)
        return 1;
    *answer = nullptr;
    const auto limit = std::numeric_limits<int>::max();
    // ZXing uses signed int indices/products and rounds hybrid blocks by +7.
    if (!pixels || width <= 0 || height <= 0 || width > limit - 7 || height > limit - 7 ||
        uint64_t(width) * uint64_t(height) > uint64_t(limit) ||
        uint64_t(width) * uint64_t(height) != length)
        return 1;
    try {
        ZXing::ReaderOptions options;
        options.setFormats(ZXing::BarcodeFormat::QRCode | ZXing::BarcodeFormat::MicroQRCode |
                           ZXing::BarcodeFormat::RMQRCode);
        options.setReturnErrors(true);
        // 0 means unlimited in supported ZXing 2.2.1 and 3.x. The default is 255.
        options.setMaxNumberOfSymbols(0);
        auto owned = std::make_unique<Answer>();
        owned->results = ZXing::ReadBarcodes(
            ZXing::ImageView(pixels, width, height, ZXing::ImageFormat::Lum), options);
        if (std::any_of(owned->results.begin(), owned->results.end(),
                        [](const auto& result) { return !wasRead(result); })) {
            // ZXing 3.x reports an empty code as a format error in the ordinary
            // pass; a clean pure-image retry recovers it. Keep the ordinary path
            // unless the pure retry is complete and clean, preserving photos and
            // multiple codes.
            auto pureOptions = options;
            pureOptions.setIsPure(true);
            auto pure = ZXing::ReadBarcodes(
                ZXing::ImageView(pixels, width, height, ZXing::ImageFormat::Lum), pureOptions);
            if (pure.size() == owned->results.size() &&
                std::all_of(pure.begin(), pure.end(),
                            [](const auto& result) { return wasRead(result); })) {
                owned->pureResults = std::move(pure);
            }
        }
        *answer = owned.release();
        return 0;
    } catch (const std::bad_alloc&) {
        return 2;
    } catch (...) {
        return 3;
    }
}

extern "C" size_t sdqr_count(const void* answer) noexcept
{
    return answer ? static_cast<const Answer*>(answer)->results.size() : 0;
}

extern "C" int sdqr_at(const void* answer, size_t index, uint8_t* valid,
                       const uint8_t** bytes, size_t* length) noexcept
{
    if (!answer || !valid || !bytes || !length)
        return 1;
    *valid = 0;
    *bytes = nullptr;
    *length = 0;
    try {
        const auto& owned = *static_cast<const Answer*>(answer);
        if (index >= owned.results.size())
            return 1;
        const auto& result = resultAt(owned, index);
        if (wasRead(result)) {
            const auto& payload = result.bytes();
            *valid = 1;
            *bytes = payload.data();
            *length = payload.size();
        }
        return 0;
    } catch (const std::bad_alloc&) {
        return 2;
    } catch (...) {
        return 3;
    }
}

// The same code as text, by the character set it names or else the one its bytes look to be in:
// for bytes that are not UTF-8. One that says it holds no text stays invalid.
extern "C" int sdqr_text(void* answer, size_t index, uint8_t* valid, const uint8_t** bytes,
                         size_t* length) noexcept
{
    if (!answer || !valid || !bytes || !length)
        return 1;
    *valid = 0;
    *bytes = nullptr;
    *length = 0;
    try {
        auto& owned = *static_cast<Answer*>(answer);
        if (index >= owned.results.size())
            return 1;
        const auto& result = resultAt(owned, index);
        if (wasRead(result) && result.contentType() != ZXing::ContentType::Binary) {
            owned.text = result.text(ZXing::TextMode::Plain);
            *valid = 1;
            *bytes = reinterpret_cast<const uint8_t*>(owned.text.data());
            *length = owned.text.size();
        }
        return 0;
    } catch (const std::bad_alloc&) {
        return 2;
    } catch (...) {
        return 3;
    }
}

extern "C" void sdqr_free(void* answer) noexcept
{
    delete static_cast<Answer*>(answer);
}
