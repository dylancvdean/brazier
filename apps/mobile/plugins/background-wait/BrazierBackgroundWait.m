#import <Foundation/Foundation.h>
#import <React/RCTBridgeModule.h>
#import <UIKit/UIKit.h>
#import <UserNotifications/UserNotifications.h>

// iOS suspends the app soon after it leaves the foreground and closes its
// connections; the host finishes the reply or image regardless. A background
// URLSession is the one request the system itself keeps open meanwhile: the
// host answers it when the job ends, the system wakes the app, and the app
// posts a local notification. The system decides when the wake happens, and
// there is none after the user force-quits the app.

typedef void (^BrazierChallengeCompletion)(NSURLSessionAuthChallengeDisposition, NSURLCredential *);
// Defined in BrazierTLSPinning.m: accepts only the paired host's certificate.
extern void BrazierHandleChallenge(id self, SEL _cmd, NSURLSession *session,
                                   NSURLAuthenticationChallenge *challenge, BrazierChallengeCompletion completion);

static NSString *const BrazierWaitSession = @"ai.brazier.mobile.wait";

@interface BrazierWaitDelegate : NSObject <NSURLSessionDownloadDelegate>
@property (nonatomic, strong) NSURLSession *session;
+ (instancetype)shared;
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
  });
  return shared;
}

- (void)start:(NSURL *)url authorization:(NSString *)authorization title:(NSString *)title body:(NSString *)body
{
  NSMutableURLRequest *request = [NSMutableURLRequest requestWithURL:url];
  [request setValue:authorization forHTTPHeaderField:@"Authorization"];
  NSURLSessionDownloadTask *task = [self.session downloadTaskWithRequest:request];
  NSData *notice = [NSJSONSerialization dataWithJSONObject:@{ @"title": title, @"body": body } options:0 error:nil];
  task.taskDescription = [[NSString alloc] initWithData:notice encoding:NSUTF8StringEncoding];
  [task resume];
}

- (void)cancelAll:(void (^)(void))done
{
  [self.session getAllTasksWithCompletionHandler:^(NSArray<NSURLSessionTask *> *tasks) {
    for (NSURLSessionTask *task in tasks) [task cancel];
    if (done) done();
  }];
}

- (void)URLSession:(NSURLSession *)session didReceiveChallenge:(NSURLAuthenticationChallenge *)challenge
 completionHandler:(BrazierChallengeCompletion)completionHandler
{
  BrazierHandleChallenge(self, _cmd, session, challenge, completionHandler);
}

- (void)URLSession:(NSURLSession *)session downloadTask:(NSURLSessionDownloadTask *)task
didFinishDownloadingToURL:(NSURL *)location
{
  NSHTTPURLResponse *response = (NSHTTPURLResponse *)task.response;
  if (![response isKindOfClass:[NSHTTPURLResponse class]] || response.statusCode != 200) return;
  NSData *data = [NSData dataWithContentsOfURL:location];
  NSDictionary *answer = data ? [NSJSONSerialization JSONObjectWithData:data options:0 error:nil] : nil;
  if (![answer isKindOfClass:[NSDictionary class]]) return;
  NSData *described = [task.taskDescription dataUsingEncoding:NSUTF8StringEncoding];
  NSDictionary *notice = described ? [NSJSONSerialization JSONObjectWithData:described options:0 error:nil] : nil;
  id active = answer[@"active"];
  BOOL running = active && active != [NSNull null] && !([active isKindOfClass:[NSNumber class]] && ![active boolValue]);
  if (running) {
    // The host's wait ran out with the job still going: ask again.
    NSString *authorization = [task.originalRequest valueForHTTPHeaderField:@"Authorization"];
    if (task.originalRequest.URL && authorization) {
      [self start:task.originalRequest.URL authorization:authorization
            title:notice[@"title"] ?: @"Brazier" body:notice[@"body"] ?: @""];
    }
    return;
  }
  // In the foreground the result is already on screen.
  __block BOOL foreground = NO;
  dispatch_sync(dispatch_get_main_queue(), ^{
    foreground = UIApplication.sharedApplication.applicationState == UIApplicationStateActive;
  });
  if (foreground) return;
  UNMutableNotificationContent *content = [UNMutableNotificationContent new];
  content.title = notice[@"title"] ?: @"Brazier";
  content.body = notice[@"body"] ?: @"";
  content.sound = UNNotificationSound.defaultSound;
  UNNotificationRequest *request = [UNNotificationRequest requestWithIdentifier:BrazierWaitSession
                                                                        content:content trigger:nil];
  [UNUserNotificationCenter.currentNotificationCenter addNotificationRequest:request withCompletionHandler:nil];
}

- (void)URLSession:(NSURLSession *)session task:(NSURLSessionTask *)task didCompleteWithError:(NSError *)error
{
}

@end

// Expo's app delegate already acknowledges the system's wake for a background
// session. Creating the session at launch is what reconnects this delegate to
// a request left with the system, so its answer is delivered here.
__attribute__((constructor)) static void BrazierBackgroundWaitInitialize(void)
{
  [NSNotificationCenter.defaultCenter
    addObserverForName:UIApplicationDidFinishLaunchingNotification object:nil queue:NSOperationQueue.mainQueue
    usingBlock:^(NSNotification *note) {
      [BrazierWaitDelegate shared];
    }];
}

@interface BrazierBackgroundWait : NSObject <RCTBridgeModule>
@end

@implementation BrazierBackgroundWait

RCT_EXPORT_MODULE()

+ (BOOL)requiresMainQueueSetup
{
  return NO;
}

RCT_EXPORT_METHOD(prepare:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject)
{
  [UNUserNotificationCenter.currentNotificationCenter
    requestAuthorizationWithOptions:(UNAuthorizationOptionAlert | UNAuthorizationOptionSound)
    completionHandler:^(BOOL granted, NSError *error) { resolve(@(granted)); }];
}

RCT_EXPORT_METHOD(wait:(NSString *)url authorization:(NSString *)authorization title:(NSString *)title
                  body:(NSString *)body resolve:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject)
{
  NSURL *target = [NSURL URLWithString:url];
  if (!target) {
    reject(@"invalid_url", @"The host address is not valid.", nil);
    return;
  }
  // One request at a time: the newest job replaces any earlier wait.
  BrazierWaitDelegate *delegate = BrazierWaitDelegate.shared;
  [delegate cancelAll:^{
    [delegate start:target authorization:authorization title:title body:body];
    resolve(nil);
  }];
}

RCT_EXPORT_METHOD(cancel:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject)
{
  [BrazierWaitDelegate.shared cancelAll:^{ resolve(nil); }];
}

@end
