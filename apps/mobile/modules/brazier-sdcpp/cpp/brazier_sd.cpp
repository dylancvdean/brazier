#include "brazier_sd.h"

#include "stable-diffusion.h"

#include <atomic>
#include <cstdio>
#include <deque>
#include <random>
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
    std::string error = last_error("Generation failed.");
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
        // By default every stage's weights stay on the GPU, which on a phone left the
        // decoder no room after the text encoder and the denoiser. Read from the file,
        // a finished stage's weights can be dropped when the next one needs the memory.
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

namespace {

// A string literal of the graph language, which reads them as JSON.
std::string quoted(const std::string& text) {
    std::string out = "\"";
    for (unsigned char c : text) {
        if (c == '"' || c == '\\') {
            out += '\\';
            out += static_cast<char>(c);
        } else if (c < 0x20) {
            char escaped[8];
            std::snprintf(escaped, sizeof escaped, "\\u%04x", c);
            out += escaped;
        } else {
            out += static_cast<char>(c);
        }
    }
    return out + "\"";
}

std::string number(double value) {
    char text[32];
    std::snprintf(text, sizeof text, "%.3f", value);
    for (char* c = text; *c; ++c) {
        if (*c == ',') *c = '.';
    }
    return text;
}

}  // namespace

std::string video_program(const VideoRequest& request, bool gpu) {
    // On the GPU, weights are read from their file for each stage and dropped after it
    // (see ImageEngine::open): the text encoder, the denoiser and the decoder never
    // hold memory together.
    const std::string place = gpu ? ", params_backend = \"disk\"" : ", backend = \"cpu\"";
    const bool wan = request.family == "wan";
    std::string source = "# version: 0.0.0\nvar {\n";
    source += "    model_path = " + quoted(request.model) + "\n";
    source += "    prompt = " + quoted(request.prompt) + "\n";
    source += "    negative_prompt = " + quoted(request.negative) + "\n";
    source += "    seed = " + std::to_string(request.seed) + "\n";
    source += "    width = " + std::to_string(request.width) + "\n";
    source += "    height = " + std::to_string(request.height) + "\n";
    source += "    frames = " + std::to_string(request.frames) + "\n";
    source += "    fps = " + std::to_string(request.fps) + "\n";
    source += "    steps = " + std::to_string(request.steps) + "\n";
    source += "    cfg_scale = " + number(request.cfg) + "\n";
    if (wan) {
        source += "    text_path = " + quoted(request.text) + "\n";
        source += "    vae_path = " + quoted(request.vae) + "\n";
        source += "}\nfn main() {\n";
        source += "    model = load_dit(model_path, family = \"wan2\"" + place + ")\n";
        source += "    text = load_text_encoder(text_path, family = \"wan2\", t5_path = text_path" + place + ")\n";
        source += "    vae = load_vae(vae_path, family = \"wan2\"" + place + ")\n";
        source += R"(    base = tensor::zeros(latent_shape(vae, width = width, height = height, frames = frames))
    positive = encode_prompt(text, prompt, width = width, height = height)
    negative = encode_prompt(text, negative_prompt, width = width, height = height)
    guided = cfg(predictor(model, positive), predictor(model, negative), scale = cfg_scale)
    sigmas = make_sigmas(guided, latent = base, steps = steps, scheduler = "discrete", flow_shift = 3.0)
    rng = make_rng("cuda", seed = seed)
    start = add_noise(guided, base, tensor::randn_like(base, rng = rng), sigma = sigmas[0])
    latent = sample(start, sigmas, predict = guided, method = "euler", rng = rng)
    video = vae_decode(vae, dit_to_vae_latents(vae, latent), tiling = tiling())
)";
    } else {
        source += "    motion_path = " + quoted(request.motion) + "\n";
        source += "}\nfn main() {\n";
        source += "    base_unet = load_unet(model_path" + place + ")\n";
        source += "    motion = animatediff::load(motion_path" + place + ")\n";
        source += "    text = load_text_encoder(model_path" + place + ")\n";
        source += "    vae = load_vae(model_path" + place + ")\n";
        source += R"(    unet = animatediff::apply(base_unet, motion)
    base = tensor::zeros(latent_shape(vae, width = width, height = height, batch = frames))
    rng = make_rng("cuda", seed = seed)
    pos = predictor(unet, encode_prompt(text, prompt), prediction = "eps")
    neg = predictor(unet, encode_prompt(text, negative_prompt), prediction = "eps")
    guided = cfg(pos, neg, scale = cfg_scale)
    sigmas = make_sigmas(guided, latent = base, scheduler = "discrete", steps = steps)
    start = add_noise(guided, base, tensor::randn_like(base, rng = rng), sigma = sigmas[0])
    latent = sample(start, sigmas, predict = guided, method = "euler", rng = rng)
    video = vae_decode(vae, unet_to_vae_latents(vae, latent), tiling = tiling())
)";
    }
    return source + "    return { video = video }\n}\n";
}

Outcome VideoEngine::generate(const VideoRequest& request, bool gpu, int threads, const Progress& progress,
                              Video& video, std::string& error) {
    if (request.family != "wan" && request.family != "animatediff") {
        error = "This is not a video model that stable-diffusion.cpp can run.";
        return Outcome::Failed;
    }
    install_hooks();
    clear_log_error();
    VideoRequest seeded = request;
    if (seeded.seed < 0) seeded.seed = std::random_device{}() & 0x7fffffff;
    const std::string source = video_program(seeded, gpu);
    sd_dgl_ctx_t* ctx = sd_dgl_ctx_create_once();
    if (!ctx || !sd_dgl_ctx_set(ctx, "enable_mmap", "true") ||
        (threads > 0 && !sd_dgl_ctx_set(ctx, "n_threads", std::to_string(threads).c_str()))) {
        error = last_error("Could not start the video model.");
        sd_dgl_ctx_free(ctx);
        return Outcome::Failed;
    }
    progress_ = progress;
    sd_dgl_ctx_set_progress_callback(
        ctx,
        [](const sd_generation_progress_t* event, void* data) {
            auto* self = static_cast<VideoEngine*>(data);
            if (self->progress_) {
                self->progress_(event->stage ? event->stage : "", event->completed, event->total);
            }
        },
        this);
    {
        std::lock_guard<std::mutex> lock(cancel_mutex_);
        ctx_ = ctx;
    }
    sd_dgl_result_t* result = nullptr;
    sd_status_t status = SD_STATUS_OK;
    std::string assertion;
    try {
        status = sd_dgl_run(ctx, source.c_str(), nullptr, 0, &result);
        if (assertion_hit) assertion = last_error("assertion failed");
    } catch (const AssertionFailed& failure) {
        assertion = failure.what();
    }
    {
        std::lock_guard<std::mutex> lock(cancel_mutex_);
        ctx_ = nullptr;
    }
    progress_ = nullptr;
    Outcome outcome = Outcome::Failed;
    const sd_tensor_t* tensor = status == SD_STATUS_OK && result ? sd_dgl_result_tensor(result, "video") : nullptr;
    if (assertion_hit) {
        error = assertion_error(assertion);
    } else if (status == SD_STATUS_CANCELLED) {
        outcome = Outcome::Cancelled;
    } else if (!tensor || sd_tensor_type(tensor) != SD_TENSOR_U8 || sd_tensor_rank(tensor) < 3 ||
               sd_tensor_rank(tensor) > 4 || sd_tensor_dim(tensor, 0) != 3) {
        error = generation_error();
    } else {
        video.width = static_cast<int>(sd_tensor_dim(tensor, 1));
        video.height = static_cast<int>(sd_tensor_dim(tensor, 2));
        video.frames = sd_tensor_rank(tensor) == 4 ? static_cast<int>(sd_tensor_dim(tensor, 3)) : 1;
        video.fps = seeded.fps;
        const auto* data = static_cast<const uint8_t*>(sd_tensor_data(tensor));
        video.pixels.assign(data, data + sd_tensor_byte_size(tensor));
        outcome = Outcome::Done;
    }
    sd_dgl_result_free(result);
    sd_dgl_ctx_free(ctx);
    return outcome;
}

void VideoEngine::cancel() {
    std::lock_guard<std::mutex> lock(cancel_mutex_);
    if (ctx_) sd_dgl_ctx_cancel(ctx_);
}

}  // namespace brazier
