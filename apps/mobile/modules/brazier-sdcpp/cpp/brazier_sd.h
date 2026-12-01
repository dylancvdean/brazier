#pragma once

#include <cstdint>
#include <functional>
#include <mutex>
#include <string>
#include <vector>

struct sd_ctx_t;
struct sd_dgl_ctx_t;
struct sd_opt;

namespace brazier {

struct ImageRequest {
    std::string prompt;
    std::string negative;
    int width = 512;
    int height = 512;
    int steps = 0;      // 0 keeps the library default
    double cfg = -1;    // negative keeps the library default
    int64_t seed = -1;  // negative picks a random seed
};

// Row-major interleaved RGB.
struct Image {
    int width = 0;
    int height = 0;
    int channels = 0;
    std::vector<uint8_t> pixels;
};

enum class Outcome { Done, Cancelled, Failed };

using Progress = std::function<void(const std::string& stage, int64_t completed, int64_t total)>;

// One stable-diffusion.cpp model at a time. load, generate and unload must not
// overlap each other; cancel may be called from any thread.
class ImageEngine {
public:
    ~ImageEngine();
    bool load(const std::string& model_path, bool gpu, int threads, std::string& error);
    Outcome generate(const ImageRequest& request, const Progress& progress, Image& image, std::string& error);
    void cancel();
    void unload();

private:
    bool open(sd_opt* options, const std::string& model_path, bool gpu, int threads, std::string& error);
    std::mutex cancel_mutex_;
    sd_ctx_t* ctx_ = nullptr;
    Progress progress_;
};

// A video model is several files: `model` is the Stable Diffusion checkpoint (AnimateDiff)
// or the Wan denoiser, `motion` the AnimateDiff motion module, `text` and `vae` Wan's
// text encoder and decoder.
struct VideoRequest {
    std::string family;  // "animatediff" or "wan"
    std::string model;
    std::string motion;
    std::string text;
    std::string vae;
    std::string prompt;
    std::string negative;
    int width = 384;
    int height = 384;
    int frames = 16;
    int fps = 8;
    int steps = 20;
    double cfg = 7;
    int64_t seed = -1;  // negative picks a random seed
};

// Frames one after another, each row-major interleaved RGB.
struct Video {
    int width = 0;
    int height = 0;
    int frames = 0;
    int fps = 0;
    std::vector<uint8_t> pixels;
};

// The program stable-diffusion.cpp runs for `request`; exposed for tests.
std::string video_program(const VideoRequest& request, bool gpu);

// Videos load their models for one run and release each as soon as its stage is done,
// so nothing stays loaded between runs. generate must not overlap itself; cancel may be
// called from any thread.
class VideoEngine {
public:
    Outcome generate(const VideoRequest& request, bool gpu, int threads, const Progress& progress, Video& video,
                     std::string& error);
    void cancel();

private:
    std::mutex cancel_mutex_;
    sd_dgl_ctx_t* ctx_ = nullptr;
    Progress progress_;
};

}  // namespace brazier
