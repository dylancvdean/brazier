#import <AVFoundation/AVFoundation.h>
#import <UIKit/UIKit.h>
#import <React/RCTEventEmitter.h>
#import <React/RCTBridgeModule.h>

// Share the pairing certificate policy with expo/fetch.
extern void BrazierHandleChallenge(id, SEL, NSURLSession *, NSURLAuthenticationChallenge *,
  void (^)(NSURLSessionAuthChallengeDisposition, NSURLCredential *));

@interface BrazierVoice : RCTEventEmitter <NSURLSessionWebSocketDelegate>
@property(nonatomic,strong) AVAudioEngine *engine;
@property(nonatomic,strong) AVAudioPlayerNode *player;
@property(nonatomic,strong) AVAudioFormat *speaker;
@property(nonatomic,strong) NSURLSession *session;
@property(nonatomic,strong) NSURLSessionWebSocketTask *socket;
@property(nonatomic,copy) NSString *ticket;
@property(nonatomic,copy) NSString *owner;
@end

@implementation BrazierVoice
RCT_EXPORT_MODULE()
+ (BOOL)requiresMainQueueSetup { return NO; }
- (dispatch_queue_t)methodQueue { return dispatch_get_main_queue(); }
- (NSArray *)supportedEvents { return @[@"BrazierVoice"]; }

- (void)emit:(NSString *)kind data:(NSString *)data {
  if (_owner) [self sendEventWithName:@"BrazierVoice" body:@{@"owner":_owner, @"kind":kind, @"data":data ?: @""}];
}
- (void)shutdown {
  if (!_owner) return;
  _owner = nil;
  [[NSNotificationCenter defaultCenter] removeObserver:self];
  [_socket cancelWithCloseCode:NSURLSessionWebSocketCloseCodeNormalClosure reason:nil];
  _socket = nil;
  [_session invalidateAndCancel];
  _session = nil;
  [_engine stop];
  [_engine.inputNode removeTapOnBus:0];
  [_player stop];
  _engine = nil;
  _player = nil;
  [[AVAudioSession sharedInstance] setActive:NO withOptions:AVAudioSessionSetActiveOptionNotifyOthersOnDeactivation error:nil];
}
- (void)interrupted:(NSNotification *)note {
  dispatch_async(dispatch_get_main_queue(), ^{
    [self emit:@"error" data:@"Audio was interrupted. Start again when ready."];
    [self shutdown];
  });
}
- (void)invalidate {
  dispatch_async(dispatch_get_main_queue(), ^{ [self shutdown]; });
  [super invalidate];
}
RCT_EXPORT_METHOD(stop:(NSString *)owner) {
  if ([_owner isEqual:owner]) [self shutdown];
}
RCT_EXPORT_METHOD(permission:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject) {
  [[AVAudioSession sharedInstance] requestRecordPermission:^(BOOL granted){ resolve(@(granted)); }];
}

- (void)URLSession:(NSURLSession *)s didReceiveChallenge:(NSURLAuthenticationChallenge *)c
 completionHandler:(void (^)(NSURLSessionAuthChallengeDisposition, NSURLCredential *))done {
  BrazierHandleChallenge(self, _cmd, s, c, done);
}
- (void)URLSession:(NSURLSession *)s task:(NSURLSessionTask *)task
 willPerformHTTPRedirection:(NSHTTPURLResponse *)response newRequest:(NSURLRequest *)request
 completionHandler:(void (^)(NSURLRequest *))done { done(nil); }
- (void)receive:(NSURLSessionWebSocketTask *)socket {
  [socket receiveMessageWithCompletionHandler:^(NSURLSessionWebSocketMessage *msg, NSError *err) {
    dispatch_async(dispatch_get_main_queue(), ^{
      if (socket != self.socket) return;
      if (err || !msg.string) { [self emit:@"error" data:@"Voice disconnected."]; [self shutdown]; return; }
      [self emit:@"message" data:msg.string];
      [self receive:socket];
    });
  }];
}
- (void)URLSession:(NSURLSession *)s webSocketTask:(NSURLSessionWebSocketTask *)task didOpenWithProtocol:(NSString *)protocol {
  if (task != _socket) return;
  if (![protocol isEqual:_ticket]) { [self emit:@"error" data:@"Invalid voice handshake."]; [self shutdown]; return; }
  [self emit:@"open" data:@""];
  [self receive:task];
}
- (void)URLSession:(NSURLSession *)s task:(NSURLSessionTask *)task didCompleteWithError:(NSError *)error {
  if (task == _socket) { [self emit:@"error" data:@"Voice connection ended."]; [self shutdown]; }
}
RCT_EXPORT_METHOD(connect:(NSString *)owner url:(NSString *)url ticket:(NSString *)ticket) {
  if (![_owner isEqual:owner]) return;
  _ticket = ticket;
  _session = [NSURLSession sessionWithConfiguration:NSURLSessionConfiguration.ephemeralSessionConfiguration
    delegate:self delegateQueue:NSOperationQueue.mainQueue];
  _socket = [_session webSocketTaskWithURL:[NSURL URLWithString:url] protocols:@[ticket]];
  [_socket resume];
}
RCT_EXPORT_METHOD(send:(NSString *)owner text:(NSString *)text) {
  if (![_owner isEqual:owner]) return;
  [_socket sendMessage:[[NSURLSessionWebSocketMessage alloc] initWithString:text] completionHandler:^(NSError *err){
    if (err) dispatch_async(dispatch_get_main_queue(), ^{
      if ([self.owner isEqual:owner]) [self emit:@"error" data:@"Could not send voice data."];
    });
  }];
}
RCT_EXPORT_METHOD(flush:(NSString *)owner) {
  if ([_owner isEqual:owner]) { [_player stop]; [_player play]; }
}
RCT_EXPORT_METHOD(play:(NSString *)owner audio:(NSString *)audio) {
  if (![_owner isEqual:owner] || !_engine.running) return;
  NSData *bytes = [[NSData alloc] initWithBase64EncodedString:audio options:0];
  NSUInteger frames = bytes.length / 2;
  if (!frames || frames > 441000) return;
  AVAudioPCMBuffer *buf = [[AVAudioPCMBuffer alloc] initWithPCMFormat:_speaker frameCapacity:(AVAudioFrameCount)frames];
  buf.frameLength = (AVAudioFrameCount)frames;
  const int16_t *samples = bytes.bytes;
  for (NSUInteger i=0;i<frames;i++) buf.floatChannelData[0][i] = samples[i] / 32768.f;
  [_player scheduleBuffer:buf completionHandler:nil];
}
RCT_EXPORT_METHOD(start:(NSString *)owner resolve:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject) {
  if (UIApplication.sharedApplication.applicationState == UIApplicationStateBackground) {
    reject(@"background", @"Return to the app to use voice.", nil);
    return;
  }
  if (_owner) { reject(@"busy", @"The microphone is in use.", nil); return; }
  _owner = owner;
  AVAudioSession *session = AVAudioSession.sharedInstance;
  NSError *error = nil;
  if (![session setCategory:AVAudioSessionCategoryPlayAndRecord mode:AVAudioSessionModeVoiceChat
     options:AVAudioSessionCategoryOptionDefaultToSpeaker | AVAudioSessionCategoryOptionAllowBluetooth error:&error]
     || ![session setActive:YES error:&error]) {
    [self shutdown]; reject(@"audio", @"Cannot activate microphone.", error); return;
  }
  _engine = [AVAudioEngine new];
  AVAudioInputNode *input = _engine.inputNode;
  [input setVoiceProcessingEnabled:YES error:nil];
  AVAudioFormat *source = [input outputFormatForBus:0];
  if (!source.channelCount || !source.sampleRate) {
    [self shutdown]; reject(@"audio", @"No microphone available.", nil); return;
  }
  _player = [AVAudioPlayerNode new];
  _speaker = [[AVAudioFormat alloc] initStandardFormatWithSampleRate:44100 channels:1];
  [_engine attachNode:_player];
  [_engine connect:_player to:_engine.mainMixerNode format:_speaker];
  AVAudioFormat *mono = [[AVAudioFormat alloc] initWithCommonFormat:AVAudioPCMFormatInt16 sampleRate:16000 channels:1 interleaved:YES];
  AVAudioConverter *converter = [[AVAudioConverter alloc] initFromFormat:source toFormat:mono];
  __weak BrazierVoice *weakSelf = self;
  [input installTapOnBus:0 bufferSize:1024 format:source block:^(AVAudioPCMBuffer *buffer, AVAudioTime *when) {
    AVAudioPCMBuffer *out = [[AVAudioPCMBuffer alloc] initWithPCMFormat:mono
      frameCapacity:(AVAudioFrameCount)ceil(buffer.frameLength * 16000.0/source.sampleRate)+64];
    __block BOOL used = NO;
    [converter convertToBuffer:out error:nil withInputFromBlock:^AVAudioBuffer *(AVAudioPacketCount count, AVAudioConverterInputStatus *status){
      if (used) { *status = AVAudioConverterInputStatus_NoDataNow; return nil; }
      used = YES;
      *status = AVAudioConverterInputStatus_HaveData;
      return buffer;
    }];
    if (!out.frameLength) return;
    NSData *pcm = [NSData dataWithBytes:out.int16ChannelData[0] length:out.frameLength*2];
    dispatch_async(dispatch_get_main_queue(), ^{
      if ([weakSelf.owner isEqual:owner]) [weakSelf emit:@"pcm" data:[pcm base64EncodedStringWithOptions:0]];
    });
  }];
  if (![_engine startAndReturnError:&error]) {
    [self shutdown]; reject(@"audio", @"Unable to start audio.", error); return;
  }
  [_player play];
  [[NSNotificationCenter defaultCenter] addObserver:self selector:@selector(interrupted:)
    name:AVAudioSessionInterruptionNotification object:session];
  [[NSNotificationCenter defaultCenter] addObserver:self selector:@selector(interrupted:)
    name:UIApplicationDidEnterBackgroundNotification object:nil];
  resolve(@YES);
}
@end
