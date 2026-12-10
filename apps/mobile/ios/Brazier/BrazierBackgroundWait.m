#import <Foundation/Foundation.h>
#import <React/RCTBridgeModule.h>
#import <React/RCTEventEmitter.h>
#import <UIKit/UIKit.h>
#import <UserNotifications/UserNotifications.h>

// iOS suspends the app soon after it leaves the foreground and closes its
// connections; the host finishes the reply, image, or Zot turn regardless.
// A background URLSession keeps per-job wait requests open meanwhile: the host
// answers when each job ends, the system wakes the app, and the app posts a
// local notification keyed by jobId with deep-link metadata.

typedef void (^BrazierChallengeCompletion)(NSURLSessionAuthChallengeDisposition, NSURLCredential *);
// Defined in BrazierTLSPinning.m: accepts only the paired host's certificate.
extern void BrazierHandleChallenge(id self, SEL _cmd, NSURLSession *session,
                                   NSURLAuthenticationChallenge *challenge, BrazierChallengeCompletion completion);

static NSString *const BrazierWaitSession = @"ai.brazier.mobile.wait";
static NSString *const BrazierWaitJobsDefaultsKey = @"ai.brazier.mobile.wait.jobs";
static NSString *const BrazierNotificationTapEvent = @"BrazierBackgroundWaitNotificationTap";

@class BrazierBackgroundWait;

@interface BrazierWaitDelegate : NSObject <NSURLSessionDownloadDelegate, UNUserNotificationCenterDelegate>
@property (nonatomic, strong) NSURLSession *session;
@property (nonatomic, weak) BrazierBackgroundWait *emitter;
@property (nonatomic, assign) BOOL hasListeners;
@property (nonatomic, strong) NSDictionary<NSString *, NSString *> *pendingTap;
+ (instancetype)shared;
- (void)startJob:(NSString *)jobId
             url:(NSURL *)url
   authorization:(NSString *)authorization
           title:(NSString *)title
            body:(NSString *)body
          screen:(NSString *)screen
        targetId:(NSString *)targetId
            done:(void (^)(void))done;
- (void)cancelJob:(NSString *)jobId done:(void (^)(void))done;
- (void)cancelAll:(void (^)(void))done;
- (NSDictionary<NSString *, NSString *> *)consumePendingTap;
@end

@interface BrazierBackgroundWait : RCTEventEmitter <RCTBridgeModule>
@end

@implementation BrazierWaitDelegate

+ (instancetype)shared
{
  static BrazierWaitDelegate *shared;
  static dispatch_once_t once;
  dispatch_once(&once, ^{
    shared = [BrazierWaitDelegate new];
    NSURLSessionConfiguration *configuration =
      [NSURLSessionConfiguration backgroundSessionConfigurationWithIdentifier:BrazierWaitSession];
    configuration.sessionSendsLaunchEvents = YES;
    configuration.discretionary = NO;
    // The host holds the request for up to an hour; the system retries one that times out.
    configuration.timeoutIntervalForRequest = 3900;
    configuration.timeoutIntervalForResource = 24 * 60 * 60;
    shared.session = [NSURLSession sessionWithConfiguration:configuration delegate:shared delegateQueue:nil];
    UNUserNotificationCenter.currentNotificationCenter.delegate = shared;
  });
  return shared;
}

- (NSDictionary<NSString *, NSDictionary *> *)persistedJobs
{
  @synchronized (self) {
    NSDictionary *stored = [NSUserDefaults.standardUserDefaults dictionaryForKey:BrazierWaitJobsDefaultsKey];
    return [stored isKindOfClass:[NSDictionary class]] ? stored : @{};
  }
}

- (void)saveMetadata:(NSDictionary *)metadata forJobId:(NSString *)jobId
{
  if (jobId.length == 0) return;
  @synchronized (self) {
    NSMutableDictionary *jobs = [self.persistedJobs mutableCopy];
    jobs[jobId] = metadata;
    [NSUserDefaults.standardUserDefaults setObject:jobs forKey:BrazierWaitJobsDefaultsKey];
  }
}

- (NSDictionary *)metadataForJobId:(NSString *)jobId
{
  if (jobId.length == 0) return nil;
  @synchronized (self) {
    NSDictionary *entry = self.persistedJobs[jobId];
    return [entry isKindOfClass:[NSDictionary class]] ? entry : nil;
  }
}

- (void)removeMetadataForJobId:(NSString *)jobId
{
  if (jobId.length == 0) return;
  @synchronized (self) {
    NSMutableDictionary *jobs = [self.persistedJobs mutableCopy];
    [jobs removeObjectForKey:jobId];
    [NSUserDefaults.standardUserDefaults setObject:jobs forKey:BrazierWaitJobsDefaultsKey];
  }
}

- (void)clearAllMetadata
{
  @synchronized (self) {
    [NSUserDefaults.standardUserDefaults removeObjectForKey:BrazierWaitJobsDefaultsKey];
  }
}

- (NSDictionary *)parseTaskDescription:(NSString *)description
{
  if (description.length == 0) return nil;
  NSData *data = [description dataUsingEncoding:NSUTF8StringEncoding];
  id parsed = data ? [NSJSONSerialization JSONObjectWithData:data options:0 error:nil] : nil;
  return [parsed isKindOfClass:[NSDictionary class]] ? parsed : nil;
}

- (NSString *)jobIdForTask:(NSURLSessionTask *)task
{
  NSDictionary *parsed = [self parseTaskDescription:task.taskDescription];
  NSString *jobId = parsed[@"jobId"];
  if ([jobId isKindOfClass:[NSString class]] && jobId.length > 0) return jobId;
  return task.taskDescription.length > 0 ? task.taskDescription : nil;
}

- (NSString *)notificationIdentifierForJobId:(NSString *)jobId
{
  return jobId.length > 0 ? [NSString stringWithFormat:@"%@.%@", BrazierWaitSession, jobId] : BrazierWaitSession;
}

- (void)enqueueTaskForJob:(NSString *)jobId
                      url:(NSURL *)url
            authorization:(NSString *)authorization
                 metadata:(NSDictionary *)metadata
{
  [self saveMetadata:metadata forJobId:jobId];
  NSMutableURLRequest *request = [NSMutableURLRequest requestWithURL:url];
  if (authorization.length > 0) {
    [request setValue:authorization forHTTPHeaderField:@"Authorization"];
  }
  NSURLSessionDownloadTask *task = [self.session downloadTaskWithRequest:request];
  NSData *encoded = [NSJSONSerialization dataWithJSONObject:metadata options:0 error:nil];
  task.taskDescription = encoded ? [[NSString alloc] initWithData:encoded encoding:NSUTF8StringEncoding] : jobId;
  [task resume];
}

- (void)startJob:(NSString *)jobId
             url:(NSURL *)url
   authorization:(NSString *)authorization
           title:(NSString *)title
            body:(NSString *)body
          screen:(NSString *)screen
        targetId:(NSString *)targetId
            done:(void (^)(void))done
{
  NSMutableDictionary *metadata = [NSMutableDictionary dictionaryWithDictionary:@{
    @"jobId": jobId ?: @"",
    @"title": title ?: @"Brazier",
    @"body": body ?: @"",
  }];
  if (screen.length > 0) metadata[@"screen"] = screen;
  if (targetId.length > 0) metadata[@"targetId"] = targetId;

  // Replace only an existing watch with the same jobId; keep other jobs alive.
  [self.session getAllTasksWithCompletionHandler:^(NSArray<NSURLSessionTask *> *tasks) {
    for (NSURLSessionTask *task in tasks) {
      if ([[self jobIdForTask:task] isEqualToString:jobId]) {
        [task cancel];
      }
    }
    [self enqueueTaskForJob:jobId url:url authorization:authorization metadata:metadata];
    if (done) done();
  }];
}

- (void)cancelJob:(NSString *)jobId done:(void (^)(void))done
{
  [self removeMetadataForJobId:jobId];
  NSString *identifier = [self notificationIdentifierForJobId:jobId];
  [UNUserNotificationCenter.currentNotificationCenter removePendingNotificationRequestsWithIdentifiers:@[identifier]];
  [self.session getAllTasksWithCompletionHandler:^(NSArray<NSURLSessionTask *> *tasks) {
    for (NSURLSessionTask *task in tasks) {
      if ([[self jobIdForTask:task] isEqualToString:jobId]) {
        [task cancel];
      }
    }
    if (done) done();
  }];
}

- (void)cancelAll:(void (^)(void))done
{
  [self clearAllMetadata];
  [self.session getAllTasksWithCompletionHandler:^(NSArray<NSURLSessionTask *> *tasks) {
    for (NSURLSessionTask *task in tasks) {
      [task cancel];
    }
    if (done) done();
  }];
}

- (void)recordAndEmitTap:(NSDictionary<NSString *, NSString *> *)payload
{
  BrazierBackgroundWait *emitter = nil;
  BOOL shouldEmit = NO;
  @synchronized (self) {
    emitter = self.emitter;
    shouldEmit = emitter != nil && self.hasListeners;
    if (!shouldEmit) {
      self.pendingTap = payload;
    }
  }
  if (shouldEmit) {
    dispatch_async(dispatch_get_main_queue(), ^{
      [emitter sendEventWithName:BrazierNotificationTapEvent body:payload];
    });
  }
}

- (NSDictionary<NSString *, NSString *> *)consumePendingTap
{
  @synchronized (self) {
    NSDictionary<NSString *, NSString *> *tap = self.pendingTap;
    self.pendingTap = nil;
    return tap;
  }
}

- (void)URLSession:(NSURLSession *)session didReceiveChallenge:(NSURLAuthenticationChallenge *)challenge
 completionHandler:(BrazierChallengeCompletion)completionHandler
{
  BrazierHandleChallenge(self, _cmd, session, challenge, completionHandler);
}

- (void)URLSession:(NSURLSession *)session downloadTask:(NSURLSessionDownloadTask *)task
didFinishDownloadingToURL:(NSURL *)location
{
  NSString *jobId = [self jobIdForTask:task];
  NSDictionary *described = [self parseTaskDescription:task.taskDescription];
  NSDictionary *stored = [self metadataForJobId:jobId];
  NSDictionary *notice = stored ?: described;

  NSHTTPURLResponse *response = (NSHTTPURLResponse *)task.response;
  if (![response isKindOfClass:[NSHTTPURLResponse class]] || response.statusCode != 200) {
    [self removeMetadataForJobId:jobId];
    return;
  }
  NSData *data = [NSData dataWithContentsOfURL:location];
  NSDictionary *answer = data ? [NSJSONSerialization JSONObjectWithData:data options:0 error:nil] : nil;
  if (![answer isKindOfClass:[NSDictionary class]]) {
    [self removeMetadataForJobId:jobId];
    return;
  }
  id active = answer[@"active"];
  BOOL running = active && active != [NSNull null] && !([active isKindOfClass:[NSNumber class]] && ![active boolValue]);
  if (running) {
    // The host's wait ran out with the job still going: ask again for this jobId.
    NSString *authorization = [task.originalRequest valueForHTTPHeaderField:@"Authorization"];
    if (task.originalRequest.URL && jobId.length > 0 && [self metadataForJobId:jobId] != nil) {
      [self enqueueTaskForJob:jobId
                          url:task.originalRequest.URL
                authorization:authorization
                     metadata:notice ?: @{ @"jobId": jobId, @"title": @"Brazier", @"body": @"" }];
    }
    return;
  }

  [self removeMetadataForJobId:jobId];

  // In the foreground the app handles completion with its own UI or in-app banner.
  __block BOOL foreground = NO;
  dispatch_sync(dispatch_get_main_queue(), ^{
    foreground = UIApplication.sharedApplication.applicationState == UIApplicationStateActive;
  });
  if (foreground) return;

  UNMutableNotificationContent *content = [UNMutableNotificationContent new];
  content.title = [notice[@"title"] isKindOfClass:[NSString class]] ? notice[@"title"] : @"Brazier";
  content.body = [notice[@"body"] isKindOfClass:[NSString class]] ? notice[@"body"] : @"";
  content.sound = UNNotificationSound.defaultSound;

  NSMutableDictionary *userInfo = [NSMutableDictionary new];
  if (jobId.length > 0) userInfo[@"jobId"] = jobId;
  if ([notice[@"screen"] isKindOfClass:[NSString class]] && [notice[@"screen"] length] > 0) {
    userInfo[@"screen"] = notice[@"screen"];
  }
  if ([notice[@"targetId"] isKindOfClass:[NSString class]] && [notice[@"targetId"] length] > 0) {
    userInfo[@"targetId"] = notice[@"targetId"];
  }
  content.userInfo = userInfo;

  NSString *identifier = [self notificationIdentifierForJobId:jobId];
  UNNotificationRequest *request = [UNNotificationRequest requestWithIdentifier:identifier
                                                                        content:content
                                                                        trigger:nil];
  [UNUserNotificationCenter.currentNotificationCenter addNotificationRequest:request withCompletionHandler:nil];
}

- (void)URLSession:(NSURLSession *)session task:(NSURLSessionTask *)task didCompleteWithError:(NSError *)error
{
  if (!error) return;
  if ([error.domain isEqualToString:NSURLErrorDomain] && error.code == NSURLErrorCancelled) return;
  NSString *jobId = [self jobIdForTask:task];
  [self removeMetadataForJobId:jobId];
}

#pragma mark - UNUserNotificationCenterDelegate

- (void)userNotificationCenter:(UNUserNotificationCenter *)center
       willPresentNotification:(UNNotification *)notification
         withCompletionHandler:(void (^)(UNNotificationPresentationOptions))completionHandler
{
  if (@available(iOS 14.0, *)) {
    completionHandler(UNNotificationPresentationOptionBanner | UNNotificationPresentationOptionSound | UNNotificationPresentationOptionList);
  } else {
    completionHandler(UNNotificationPresentationOptionAlert | UNNotificationPresentationOptionSound);
  }
}

- (void)userNotificationCenter:(UNUserNotificationCenter *)center
didReceiveNotificationResponse:(UNNotificationResponse *)response
         withCompletionHandler:(void (^)(void))completionHandler
{
  NSDictionary *userInfo = response.notification.request.content.userInfo;
  NSString *screen = [userInfo[@"screen"] isKindOfClass:[NSString class]] ? userInfo[@"screen"] : nil;
  NSString *targetId = [userInfo[@"targetId"] isKindOfClass:[NSString class]] ? userInfo[@"targetId"] : nil;
  if (screen.length > 0) {
    NSMutableDictionary<NSString *, NSString *> *payload = [NSMutableDictionary dictionaryWithObject:screen forKey:@"screen"];
    if (targetId.length > 0) payload[@"targetId"] = targetId;
    [self recordAndEmitTap:payload];
  }
  completionHandler();
}

@end

// Expo's app delegate already acknowledges the system's wake for a background
// session. Creating the session and registering the notification center
// delegate at launch reconnects background tasks and captures notification taps.
__attribute__((constructor)) static void BrazierBackgroundWaitInitialize(void)
{
  [NSNotificationCenter.defaultCenter
    addObserverForName:UIApplicationDidFinishLaunchingNotification object:nil queue:NSOperationQueue.mainQueue
    usingBlock:^(NSNotification *note) {
      [BrazierWaitDelegate shared];
    }];
}

@implementation BrazierBackgroundWait

RCT_EXPORT_MODULE()

+ (BOOL)requiresMainQueueSetup
{
  return NO;
}

- (instancetype)init
{
  self = [super init];
  if (self) {
    BrazierWaitDelegate.shared.emitter = self;
  }
  return self;
}

- (NSArray<NSString *> *)supportedEvents
{
  return @[BrazierNotificationTapEvent];
}

- (void)startObserving
{
  @synchronized (BrazierWaitDelegate.shared) {
    BrazierWaitDelegate.shared.emitter = self;
    BrazierWaitDelegate.shared.hasListeners = YES;
  }
}

- (void)stopObserving
{
  @synchronized (BrazierWaitDelegate.shared) {
    BrazierWaitDelegate.shared.hasListeners = NO;
  }
}

RCT_EXPORT_METHOD(prepare:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject)
{
  [BrazierWaitDelegate shared];
  [UNUserNotificationCenter.currentNotificationCenter
    requestAuthorizationWithOptions:(UNAuthorizationOptionAlert | UNAuthorizationOptionSound)
    completionHandler:^(BOOL granted, NSError *error) { resolve(@(granted)); }];
}

RCT_EXPORT_METHOD(wait:(NSString *)jobId
                   url:(NSString *)url
         authorization:(NSString *)authorization
                 title:(NSString *)title
                  body:(NSString *)body
                screen:(NSString *)screen
              targetId:(NSString *)targetId
                   pin:(NSString *)pin
               resolve:(RCTPromiseResolveBlock)resolve
                reject:(RCTPromiseRejectBlock)reject)
{
  (void)pin;
  NSURL *target = [NSURL URLWithString:url];
  if (!target) {
    reject(@"invalid_url", @"The host address is not valid.", nil);
    return;
  }
  NSString *key = jobId.length > 0 ? jobId : @"default";
  [BrazierWaitDelegate.shared startJob:key
                                   url:target
                         authorization:authorization
                                 title:title
                                  body:body
                                screen:screen
                              targetId:targetId
                                  done:^{ resolve(nil); }];
}

RCT_EXPORT_METHOD(cancel:(NSString *)jobId resolve:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject)
{
  if (jobId.length == 0) {
    [BrazierWaitDelegate.shared cancelAll:^{ resolve(nil); }];
    return;
  }
  [BrazierWaitDelegate.shared cancelJob:jobId done:^{ resolve(nil); }];
}

RCT_EXPORT_METHOD(cancelAll:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject)
{
  [BrazierWaitDelegate.shared cancelAll:^{ resolve(nil); }];
}

RCT_EXPORT_METHOD(consumePendingNotificationTap:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject)
{
  resolve([BrazierWaitDelegate.shared consumePendingTap]);
}

@end
