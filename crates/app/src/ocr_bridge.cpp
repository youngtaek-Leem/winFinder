#include <tesseract/baseapi.h>
#include <memory>
#include <string_view>
#include <vector>

namespace {
struct Models {
    const char* english;
    size_t english_size;
    const char* korean;
    size_t korean_size;
};

thread_local const Models* loading_models = nullptr;

bool read_model(const char* path, std::vector<char>* data) {
    if (!loading_models) return false;
    const std::string_view filename(path);
    const auto last_separator = filename.find_last_of("/\\");
    const auto name = filename.substr(last_separator == filename.npos ? 0 : last_separator + 1);
    const char* bytes;
    size_t size;
    if (name == "eng.traineddata") {
        bytes = loading_models->english;
        size = loading_models->english_size;
    } else if (name == "kor.traineddata") {
        bytes = loading_models->korean;
        size = loading_models->korean_size;
    } else {
        return false;
    }
    data->assign(bytes, bytes + size);
    return true;
}
}

extern "C" tesseract::TessBaseAPI* winfinder_ocr_open(
    const char* english, size_t english_size, const char* korean, size_t korean_size
) noexcept {
    const Models models{english, english_size, korean, korean_size};
    try {
        auto api = std::make_unique<tesseract::TessBaseAPI>();
        loading_models = &models;
        const int status = api->Init(nullptr, 0, "kor+eng", tesseract::OEM_LSTM_ONLY,
            nullptr, 0, nullptr, nullptr, false, read_model);
        loading_models = nullptr;
        if (status != 0) return nullptr;
        api->SetPageSegMode(tesseract::PSM_AUTO);
        return api.release();
    } catch (...) {
        loading_models = nullptr;
        return nullptr;
    }
}

extern "C" char* winfinder_ocr_read(
    tesseract::TessBaseAPI* api, const unsigned char* pixels, int width, int height
) noexcept {
    try {
        api->SetImage(pixels, width, height, 1, width);
        api->SetSourceResolution(250);
        char* text = api->GetUTF8Text();
        api->Clear();
        return text;
    } catch (...) {
        return nullptr;
    }
}

extern "C" void winfinder_ocr_free(char* text) noexcept {
    delete[] text;
}

extern "C" void winfinder_ocr_close(tesseract::TessBaseAPI* api) noexcept {
    delete api;
}
