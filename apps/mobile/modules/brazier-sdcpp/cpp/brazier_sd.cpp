#include "brazier_sd.h"

#include "stable-diffusion.h"

#include <atomic>
#include <deque>
#include <stdexcept>

// From ggml.h, which the library's public headers do not include.
extern "C" {
typedef void (*ggml_abort_callback_t)(const char* error_message);
ggml_abort_callback_t ggml_set_abort_callback(ggml_abort_callback_t callback);
}

namespace brazier {

namespace {

std::mutex log_mutex;
std::string last_log_error;
// The warnings and errors that led up to a failure: the last error alone often
// names only the step that failed, not why (memory figures are logged as warnings).
std::deque<std::string> recent_log;
constexpr size_t recent_log_limit = 8;
// The library turns most exceptions into a failed status itself, so the hook
// also records that it fired.
std::atomic<bool> assertion_hit{false};

// A failed assertion inside the library would otherwise abort the whole app.
// Thrown as an exception it unwinds to generate() or load(), which report it
// and drop the model, whose state can no longer be trusted.
struct AssertionFailed : std::runtime_error {
    using std::runtime_error::runtime_error;
};

void install_hooks() {
    static std::once_flag once;
    std::call_once(once, [] {
        ggml_set_abort_callback([](const char* message) {
            assertion_hit = true;
            throw AssertionFailed(message ? message : "assertion failed");
        });
        sd_set_log_callback(
            [](sd_log_level_t level, const char* text, void*) {
                // Errors logged after the assertion only repeat it.
                if ((level != SD_LOG_ERROR && level != SD_LOG_WARN) || !text || assertion_hit) return;
                std::string line = text;
                while (!line.empty() && (line.back() == '\n' || line.back() == '\r')) {
                    line.pop_back();
                }
                if (line.empty()) return;
                std::lock_guard<std::mutex> lock(log_mutex);
                if (level == SD_LOG_ERROR) last_log_error = line;
                recent_log.push_back(std::move(line));
                if (recent_log.size() > recent_log_limit) recent_log.pop_front();
            },
            nullptr);
    });
}

void clear_log_error() {
    assertion_hit = false;
    std::lock_guard<std::mutex> lock(log_mutex);
    last_log_error.clear();
    recent_log.clear();
}

// The earlier log lines, for the end of an error message. Call with log_mutex held.
std::string log_tail() {
    std::string tail;
    for (const auto& line : recent_log) {
        if (line != last_log_error) tail += "\n" + line;
    }
    return tail.empty() ? tail : "\nLog:" + tail;
}

// The library's assertions only name a source line; the error it logged just
// before says what went wrong.
std::string assertion_error(const std::string& assertion) {
    std::lock_guard<std::mutex> lock(log_mutex);
    std::string reason = last_log_error.empty() ? assertion : last_log_error + " (" + assertion + ")";
    return "The image model stopped with an internal error: " + reason + log_tail();
}

std::string last_error(const char* fallback) {
    const char* text = sd_get_last_error();
    return text && *text ? text : fallback;
}

// A failed generation reports where it stopped; the error logged on the way says why.
std::string generation_error() {
    std::string error = last_error("Image generation failed.");
    std::lock_guard<std::mutex> lock(log_mutex);
    if (!last_log_error.empty() && error.find(last_log_error) == std::string::npos &&
        last_log_error.find(error) == std::string::npos) {
        error += " (" + last_log_error + ")";
    }
    return error + log_tail();
}

struct Options {
    sd_opt_t* value;
    ~Options() { sd_opt_free(value); }
};

}  // namespace

ImageEngine::~ImageEngine() {
    unload();
}

bool ImageEngine::load(const std::string& model_path, bool gpu, int threads, std::string& error) {
    unload();
    install_hooks();
    clear_log_error();
    Options options{sd_ctx_opt_create()};
    bool opened = false;
    try {
        opened = open(options.value, model_path, gpu, threads, error);
    } catch (const AssertionFailed& failure) {
        error = failure.what();
    }
    if (assertion_hit) {
        error = assertion_error(error);
        unload();
        return false;
    }
    return opened;
}

bool ImageEngine::open(sd_opt* options, const std::string& model_path, bool gpu, int threads, std::string& error) {
    sd_ctx_t* ctx = nullptr;
    // Weights stay memory-mapped so that they are file-backed pages the system
    // can evict, instead of counting against the app's memory limit.
    if (!options ||
        sd_opt_set_string(options, "model_path", model_path.c_str()) != SD_STATUS_OK ||
        sd_opt_set_bool(options, "enable_mmap", true) != SD_STATUS_OK ||
        (threads > 0 && sd_opt_set_int(options, "n_threads", threads) != SD_STATUS_OK) ||
        (!gpu && sd_opt_set_string(options, "backend", "cpu") != SD_STATUS_OK) ||
        // On the GPU the weights would otherwise stay there for good, converted to a
        // format several times the file's size: the text encoder and the denoiser then
        // leave the decoder no room. Read from the file as each stage needs them, they
        // can be dropped when the next stage needs the memory.
        (gpu && sd_opt_set_string(options, "params_backend", "disk") != SD_STATUS_OK) ||
        sd_ctx_create(options, &ctx) != SD_STATUS_OK) {
        error = last_error("Could not open the model.");
        return false;
    }
    if (!sd_ctx_supports_image_generation(ctx)) {
        error = "This file is not an image model that stable-diffusion.cpp can run.";
        sd_ctx_free(ctx);
        return false;
    }
    sd_set_generation_progress_callback(
        ctx,
        [](const sd_generation_progress_t* event, void* data) {
            auto* self = static_cast<ImageEngine*>(data);
            if (self->progress_) {
                self->progress_(event->stage ? event->stage : "", event->completed, event->total);
            }
        },
        this);
    std::lock_guard<std::mutex> lock(cancel_mutex_);
    ctx_ = ctx;
    return true;
}

Outcome ImageEngine::generate(const ImageRequest& request, const Progress& progress, Image& image, std::string& error) {
    if (!ctx_) {
        error = "No image model is loaded.";
        return Outcome::Failed;
    }
    Options options{sd_img_gen_opt_create()};
    bool ok = options.value &&
              sd_opt_set_string(options.value, "prompt", request.prompt.c_str()) == SD_STATUS_OK &&
              sd_opt_set_string(options.value, "negative_prompt", request.negative.c_str()) == SD_STATUS_OK &&
              sd_opt_set_int(options.value, "width", request.width) == SD_STATUS_OK &&
              sd_opt_set_int(options.value, "height", request.height) == SD_STATUS_OK &&
              sd_opt_set_int(options.value, "seed", request.seed) == SD_STATUS_OK &&
              // Decoding in tiles keeps the VAE's working memory within a phone's limit.
              sd_opt_set_bool(options.value, "vae_tiling.enabled", true) == SD_STATUS_OK &&
              (request.steps <= 0 || sd_opt_set_int(options.value, "sample.steps", request.steps) == SD_STATUS_OK) &&
              (request.cfg < 0 ||
               sd_opt_set_float(options.value, "sample.guidance.txt_cfg", request.cfg) == SD_STATUS_OK);
    if (!ok) {
        error = last_error("Those image settings are not valid.");
        return Outcome::Failed;
    }
    progress_ = progress;
    sd_cancel_generation(ctx_, SD_CANCEL_RESET);
    clear_log_error();
    sd_result_t* result = nullptr;
    sd_status_t status = SD_STATUS_OK;
    std::string assertion;
    try {
        status = sd_generate_image(ctx_, options.value, &result);
        if (assertion_hit) assertion = last_error("assertion failed");
    } catch (const AssertionFailed& failure) {
        assertion = failure.what();
    }
    progress_ = nullptr;
    if (assertion_hit) {
        sd_result_free(result);
        error = assertion_error(assertion);
        unload();
        return Outcome::Failed;
    }
    if (status == SD_STATUS_CANCELLED) {
        sd_result_free(result);
        return Outcome::Cancelled;
    }
    const sd_tensor_t* tensor =
        status == SD_STATUS_OK && result && sd_result_get_image_count(result) > 0 ? sd_result_get_image(result, 0) : nullptr;
    if (!tensor || sd_tensor_type(tensor) != SD_TENSOR_U8 || sd_tensor_rank(tensor) != 3) {
        error = generation_error();
        sd_result_free(result);
        return Outcome::Failed;
    }
    image.channels = static_cast<int>(sd_tensor_dim(tensor, 0));
    image.width = static_cast<int>(sd_tensor_dim(tensor, 1));
    image.height = static_cast<int>(sd_tensor_dim(tensor, 2));
    const auto* data = static_cast<const uint8_t*>(sd_tensor_data(tensor));
    image.pixels.assign(data, data + sd_tensor_byte_size(tensor));
    sd_result_free(result);
    return Outcome::Done;
}

void ImageEngine::cancel() {
    std::lock_guard<std::mutex> lock(cancel_mutex_);
    if (ctx_) sd_cancel_generation(ctx_, SD_CANCEL_ALL);
}

void ImageEngine::unload() {
    sd_ctx_t* ctx = nullptr;
    {
        std::lock_guard<std::mutex> lock(cancel_mutex_);
        ctx = ctx_;
        ctx_ = nullptr;
    }
    sd_ctx_free(ctx);
}

}  // namespace brazier
