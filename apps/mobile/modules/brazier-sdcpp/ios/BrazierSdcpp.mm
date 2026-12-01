#import <AVFoundation/AVFoundation.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <React/RCTBridgeModule.h>
#import <React/RCTEventEmitter.h>
#import <CommonCrypto/CommonDigest.h>
#import <UIKit/UIKit.h>

#include "brazier_sd.h"

static NSString *const BrazierSdcppProgress = @"BrazierSdcppProgress";

// ggml's Metal backend needs GPU features that arrived with the A14. On older
// chips, and in the Simulator, unsupported operations fall back to the CPU in a
// way that crashes, so those run on the CPU entirely.
static BOOL BrazierSdcppUsesMetal(void)
{
#if TARGET_OS_SIMULATOR
  return NO;
#else
  id<MTLDevice> device = MTLCreateSystemDefaultDevice();
  return device != nil && [device supportsFamily:MTLGPUFamilyApple7];
#endif
}

@interface BrazierSdcpp : RCTEventEmitter <RCTBridgeModule>
@end

@implementation BrazierSdcpp {
  brazier::ImageEngine _engine;
  brazier::VideoEngine _video;
  dispatch_queue_t _queue;
  BOOL _listening;
}

RCT_EXPORT_MODULE()

+ (BOOL)requiresMainQueueSetup
{
  return NO;
}

- (instancetype)init
{
  if ((self = [super init])) {
    _queue = dispatch_queue_create("ai.brazier.sdcpp", DISPATCH_QUEUE_SERIAL);
  }
  return self;
}

- (NSArray<NSString *> *)supportedEvents
{
  return @[BrazierSdcppProgress];
}

- (void)startObserving
{
  _listening = YES;
}

- (void)stopObserving
{
  _listening = NO;
}

RCT_EXPORT_METHOD(load:(NSString *)path
                  resolve:(RCTPromiseResolveBlock)resolve
                  reject:(RCTPromiseRejectBlock)reject)
{
  dispatch_async(_queue, ^{
    std::string error;
    // Leave the efficiency cores to the rest of the app.
    int threads = MAX(1, (int)NSProcessInfo.processInfo.activeProcessorCount - 2);
    if (self->_engine.load(path.UTF8String, BrazierSdcppUsesMetal(), threads, error)) {
      resolve(nil);
    } else {
      reject(@"load", @(error.c_str()), nil);
    }
  });
}

RCT_EXPORT_METHOD(generate:(NSDictionary *)options
                  resolve:(RCTPromiseResolveBlock)resolve
                  reject:(RCTPromiseRejectBlock)reject)
{
  dispatch_async(_queue, ^{
    brazier::ImageRequest request;
    request.prompt = [options[@"prompt"] UTF8String] ?: "";
    request.negative = [options[@"negative"] UTF8String] ?: "";
    request.width = [options[@"width"] intValue];
    request.height = [options[@"height"] intValue];
    request.steps = [options[@"steps"] intValue];
    request.cfg = options[@"cfg"] ? [options[@"cfg"] doubleValue] : -1;
    request.seed = options[@"seed"] ? [options[@"seed"] longLongValue] : -1;
    NSString *output = options[@"output"];
    if ([output hasPrefix:@"file://"]) output = [NSURL URLWithString:output].path;

    brazier::Image image;
    std::string error;
    __weak BrazierSdcpp *weak = self;
    brazier::Outcome outcome = self->_engine.generate(
      request,
      [weak](const std::string &stage, int64_t completed, int64_t total) {
        BrazierSdcpp *module = weak;
        if (module && module->_listening) {
          [module sendEventWithName:BrazierSdcppProgress
                               body:@{@"stage": @(stage.c_str()), @"completed": @(completed), @"total": @(total)}];
        }
      },
      image, error);
    if (outcome == brazier::Outcome::Cancelled) {
      reject(@"cancelled", @"Generation cancelled.", nil);
      return;
    }
    if (outcome == brazier::Outcome::Failed) {
      reject(@"generate", @(error.c_str()), nil);
      return;
    }
    NSData *png = BrazierSdcppPNG(image);
    if (!png || ![png writeToFile:output atomically:YES]) {
      reject(@"generate", @"Could not save the generated image.", nil);
      return;
    }
    unsigned char digest[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256(png.bytes, (CC_LONG)png.length, digest);
    NSMutableString *sha256 = [NSMutableString stringWithCapacity:CC_SHA256_DIGEST_LENGTH * 2];
    for (int i = 0; i < CC_SHA256_DIGEST_LENGTH; i++) [sha256 appendFormat:@"%02x", digest[i]];
    resolve(@{@"width": @(image.width), @"height": @(image.height), @"size": @(png.length), @"sha256": sha256});
  });
}

// A video's models are opened for the run and released as each stage ends, so there is no load step.
RCT_EXPORT_METHOD(generateVideo:(NSDictionary *)options
                  resolve:(RCTPromiseResolveBlock)resolve
                  reject:(RCTPromiseRejectBlock)reject)
{
  dispatch_async(_queue, ^{
    // The image model would otherwise hold memory the video stages need.
    self->_engine.unload();
    NSString *(^path)(NSString *) = ^NSString *(NSString *key) {
      NSString *value = options[key];
      if (![value isKindOfClass:NSString.class]) return @"";
      return [value hasPrefix:@"file://"] ? [NSURL URLWithString:value].path : value;
    };
    brazier::VideoRequest request;
    request.family = [options[@"family"] UTF8String] ?: "";
    request.model = path(@"model").UTF8String;
    request.motion = path(@"motion").UTF8String;
    request.text = path(@"text").UTF8String;
    request.vae = path(@"vae").UTF8String;
    request.prompt = [options[@"prompt"] UTF8String] ?: "";
    request.negative = [options[@"negative"] UTF8String] ?: "";
    request.width = [options[@"width"] intValue];
    request.height = [options[@"height"] intValue];
    request.frames = [options[@"frames"] intValue];
    request.fps = [options[@"fps"] intValue];
    request.steps = [options[@"steps"] intValue];
    request.cfg = [options[@"cfg"] doubleValue];
    request.seed = options[@"seed"] ? [options[@"seed"] longLongValue] : -1;
    NSString *output = path(@"output");

    brazier::Video video;
    std::string error;
    int threads = MAX(1, (int)NSProcessInfo.processInfo.activeProcessorCount - 2);
    __weak BrazierSdcpp *weak = self;
    brazier::Outcome outcome = self->_video.generate(
      request, BrazierSdcppUsesMetal(), threads,
      [weak](const std::string &stage, int64_t completed, int64_t total) {
        BrazierSdcpp *module = weak;
        if (module && module->_listening) {
          [module sendEventWithName:BrazierSdcppProgress
                               body:@{@"stage": @(stage.c_str()), @"completed": @(completed), @"total": @(total)}];
        }
      },
      video, error);
    if (outcome == brazier::Outcome::Cancelled) {
      reject(@"cancelled", @"Generation cancelled.", nil);
      return;
    }
    if (outcome == brazier::Outcome::Failed) {
      reject(@"generate", @(error.c_str()), nil);
      return;
    }
    NSString *failure = BrazierSdcppWriteMP4(video, output);
    NSData *file = failure ? nil : [NSData dataWithContentsOfFile:output options:NSDataReadingMappedIfSafe error:nil];
    if (!file) {
      reject(@"generate", failure ?: @"Could not save the generated video.", nil);
      return;
    }
    unsigned char digest[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256(file.bytes, (CC_LONG)file.length, digest);
    NSMutableString *sha256 = [NSMutableString stringWithCapacity:CC_SHA256_DIGEST_LENGTH * 2];
    for (int i = 0; i < CC_SHA256_DIGEST_LENGTH; i++) [sha256 appendFormat:@"%02x", digest[i]];
    resolve(@{@"width": @(video.width), @"height": @(video.height), @"frames": @(video.frames), @"fps": @(video.fps),
              @"size": @(file.length), @"sha256": sha256});
  });
}

RCT_EXPORT_METHOD(cancel)
{
  _engine.cancel();
  _video.cancel();
}

RCT_EXPORT_METHOD(unload:(RCTPromiseResolveBlock)resolve
                  reject:(RCTPromiseRejectBlock)reject)
{
  dispatch_async(_queue, ^{
    self->_engine.unload();
    resolve(nil);
  });
}

// H.264 in an MP4, which Photos and the app's player both take. Returns what went wrong, or nil.
static NSString *BrazierSdcppWriteMP4(const brazier::Video &video, NSString *output)
{
  size_t frame = (size_t)video.width * video.height * 3;
  // H.264 needs even dimensions.
  if (video.width <= 0 || video.height <= 0 || video.width % 2 || video.height % 2 || video.frames <= 0 ||
      video.fps <= 0 || video.pixels.size() != frame * video.frames) {
    return @"The video model returned frames that cannot be saved.";
  }
  NSURL *url = [NSURL fileURLWithPath:output];
  [NSFileManager.defaultManager removeItemAtURL:url error:nil];
  NSError *error = nil;
  AVAssetWriter *writer = [AVAssetWriter assetWriterWithURL:url fileType:AVFileTypeMPEG4 error:&error];
  if (!writer) return error.localizedDescription ?: @"Could not save the generated video.";
  AVAssetWriterInput *input = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeVideo outputSettings:@{
    AVVideoCodecKey: AVVideoCodecTypeH264, AVVideoWidthKey: @(video.width), AVVideoHeightKey: @(video.height),
  }];
  input.expectsMediaDataInRealTime = NO;
  AVAssetWriterInputPixelBufferAdaptor *adaptor = [AVAssetWriterInputPixelBufferAdaptor
    assetWriterInputPixelBufferAdaptorWithAssetWriterInput:input sourcePixelBufferAttributes:@{
      (id)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_32BGRA),
      (id)kCVPixelBufferWidthKey: @(video.width), (id)kCVPixelBufferHeightKey: @(video.height),
    }];
  if (![writer canAddInput:input]) return @"This device cannot encode the generated video.";
  [writer addInput:input];
  if (![writer startWriting]) return writer.error.localizedDescription ?: @"Could not save the generated video.";
  [writer startSessionAtSourceTime:kCMTimeZero];
  BOOL ok = YES;
  for (int index = 0; ok && index < video.frames; index++) {
    CVPixelBufferRef buffer = NULL;
    if (!adaptor.pixelBufferPool ||
        CVPixelBufferPoolCreatePixelBuffer(NULL, adaptor.pixelBufferPool, &buffer) != kCVReturnSuccess || !buffer) {
      ok = NO;
      break;
    }
    CVPixelBufferLockBaseAddress(buffer, 0);
    uint8_t *base = (uint8_t *)CVPixelBufferGetBaseAddress(buffer);
    size_t stride = CVPixelBufferGetBytesPerRow(buffer);
    const uint8_t *source = video.pixels.data() + frame * index;
    for (int y = 0; y < video.height; y++) {
      uint8_t *row = base + stride * y;
      for (int x = 0; x < video.width; x++, source += 3, row += 4) {
        row[0] = source[2];
        row[1] = source[1];
        row[2] = source[0];
        row[3] = 255;
      }
    }
    CVPixelBufferUnlockBaseAddress(buffer, 0);
    // The encoder takes frames at its own pace; this is not the main thread, so waiting for it is fine.
    for (int waited = 0; !input.readyForMoreMediaData && waited < 5000 && writer.status == AVAssetWriterStatusWriting; waited++) {
      [NSThread sleepForTimeInterval:0.002];
    }
    ok = input.readyForMoreMediaData && [adaptor appendPixelBuffer:buffer withPresentationTime:CMTimeMake(index, video.fps)];
    CVPixelBufferRelease(buffer);
  }
  if (!ok) {
    NSString *reason = writer.error.localizedDescription;
    [writer cancelWriting];
    return reason ?: @"Could not encode the generated video.";
  }
  [input markAsFinished];
  [writer endSessionAtSourceTime:CMTimeMake(video.frames, video.fps)];
  dispatch_semaphore_t done = dispatch_semaphore_create(0);
  [writer finishWritingWithCompletionHandler:^{ dispatch_semaphore_signal(done); }];
  dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
  return writer.status == AVAssetWriterStatusCompleted ? nil
    : (writer.error.localizedDescription ?: @"Could not save the generated video.");
}

static NSData *BrazierSdcppPNG(const brazier::Image &image)
{
  if (image.channels != 3 || image.width <= 0 || image.height <= 0 ||
      image.pixels.size() != (size_t)image.width * image.height * 3) {
    return nil;
  }
  CGDataProviderRef provider = CGDataProviderCreateWithData(NULL, image.pixels.data(), image.pixels.size(), NULL);
  CGColorSpaceRef space = CGColorSpaceCreateDeviceRGB();
  CGImageRef pixels = CGImageCreate(image.width, image.height, 8, 24, (size_t)image.width * 3, space,
                                    (CGBitmapInfo)kCGImageAlphaNone, provider, NULL, false, kCGRenderingIntentDefault);
  NSData *png = pixels ? UIImagePNGRepresentation([UIImage imageWithCGImage:pixels]) : nil;
  CGImageRelease(pixels);
  CGColorSpaceRelease(space);
  CGDataProviderRelease(provider);
  return png;
}

@end
