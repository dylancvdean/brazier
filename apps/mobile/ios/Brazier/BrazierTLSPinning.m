#import <CommonCrypto/CommonDigest.h>
#import <Foundation/Foundation.h>
#import <React/RCTBridgeModule.h>
#import <objc/runtime.h>
#import <os/lock.h>
#import <Security/Security.h>

// Brazier daemons on a local network serve a self-signed certificate. Pairing
// invites carry its SHA-256, and only that exact certificate is accepted for
// the pinned host and port. Every other host keeps the system's trust policy.
static NSMutableDictionary<NSString *, NSString *> *BrazierPins;
static os_unfair_lock BrazierPinsLock = OS_UNFAIR_LOCK_INIT;

static NSString *BrazierPinFor(NSString *host, NSInteger port)
{
  NSString *key = [NSString stringWithFormat:@"%@:%ld", host.lowercaseString, (long)port];
  os_unfair_lock_lock(&BrazierPinsLock);
  NSString *pin = BrazierPins[key];
  os_unfair_lock_unlock(&BrazierPinsLock);
  return pin;
}

static NSString *BrazierLeafSha256(SecTrustRef trust)
{
  CFArrayRef chain = SecTrustCopyCertificateChain(trust);
  if (!chain) return nil;
  NSString *hex = nil;
  if (CFArrayGetCount(chain) > 0) {
    SecCertificateRef leaf = (SecCertificateRef)CFArrayGetValueAtIndex(chain, 0);
    NSData *der = CFBridgingRelease(SecCertificateCopyData(leaf));
    unsigned char digest[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256(der.bytes, (CC_LONG)der.length, digest);
    NSMutableString *value = [NSMutableString stringWithCapacity:CC_SHA256_DIGEST_LENGTH * 2];
    for (int index = 0; index < CC_SHA256_DIGEST_LENGTH; index++) [value appendFormat:@"%02x", digest[index]];
    hex = value;
  }
  CFRelease(chain);
  return hex;
}

// Also answers for the background session in BrazierBackgroundWait.m.
typedef void (^BrazierChallengeCompletion)(NSURLSessionAuthChallengeDisposition, NSURLCredential *);

void BrazierHandleChallenge(id self, SEL _cmd, NSURLSession *session,
                                   NSURLAuthenticationChallenge *challenge, BrazierChallengeCompletion completion)
{
  NSURLProtectionSpace *space = challenge.protectionSpace;
  NSString *pin = [space.authenticationMethod isEqualToString:NSURLAuthenticationMethodServerTrust]
    ? BrazierPinFor(space.host, space.port) : nil;
  if (!pin || !space.serverTrust) {
    completion(NSURLSessionAuthChallengePerformDefaultHandling, nil);
    return;
  }
  if ([BrazierLeafSha256(space.serverTrust) isEqualToString:pin]) {
    completion(NSURLSessionAuthChallengeUseCredential, [NSURLCredential credentialForTrust:space.serverTrust]);
  } else {
    completion(NSURLSessionAuthChallengeCancelAuthenticationChallenge, nil);
  }
}

static void BrazierInstallChallengeHandler(NSString *className)
{
  Class target = NSClassFromString(className);
  SEL selector = @selector(URLSession:didReceiveChallenge:completionHandler:);
  if (!target || class_getInstanceMethod(target, selector)) return;
  class_addMethod(target, selector, (IMP)BrazierHandleChallenge, "v@:@@@?");
}

// expo/fetch and React Native's fetch each own one URLSession delegate. Both
// only forward task-level challenges, so add the session-level server trust
// handler that URLSession consults first.
static void BrazierInstallChallengeHandlers(void)
{
  BrazierInstallChallengeHandler(@"ExpoModulesCore.URLSessionSessionDelegateProxy");
  BrazierInstallChallengeHandler(@"RCTHTTPRequestHandler");
}

// RCT_EXPORT_MODULE defines +load, so install from an image constructor.
__attribute__((constructor)) static void BrazierTLSPinningInitialize(void)
{
  BrazierPins = [NSMutableDictionary new];
  BrazierInstallChallengeHandlers();
}

// An invite must not change the trust policy or reuse the connection of
// a saved host. Each pairing POST gets its own short-lived URLSession.
@interface BrazierPairingRequest : NSObject <NSURLSessionDataDelegate>
@property(nonatomic, copy) NSString *pin;
@property(nonatomic, strong) NSMutableData *data;
@property(nonatomic, copy) RCTPromiseResolveBlock resolve;
@property(nonatomic, copy) RCTPromiseRejectBlock reject;
@property(nonatomic, copy) NSString *failure;
@end

@implementation BrazierPairingRequest
- (void)URLSession:(NSURLSession *)session didReceiveChallenge:(NSURLAuthenticationChallenge *)challenge
 completionHandler:(BrazierChallengeCompletion)completion
{
  NSURLProtectionSpace *space = challenge.protectionSpace;
  if ([space.authenticationMethod isEqualToString:NSURLAuthenticationMethodServerTrust] &&
      space.serverTrust && [BrazierLeafSha256(space.serverTrust) isEqualToString:self.pin]) {
    completion(NSURLSessionAuthChallengeUseCredential, [NSURLCredential credentialForTrust:space.serverTrust]);
  } else {
    self.failure = @"The host certificate does not match the pinned Brazier certificate.";
    completion(NSURLSessionAuthChallengeCancelAuthenticationChallenge, nil);
  }
}

- (void)URLSession:(NSURLSession *)session task:(NSURLSessionTask *)task
 willPerformHTTPRedirection:(NSHTTPURLResponse *)response newRequest:(NSURLRequest *)request
 completionHandler:(void (^)(NSURLRequest *))completion
{
  completion(nil);
}

- (void)URLSession:(NSURLSession *)session dataTask:(NSURLSessionDataTask *)task didReceiveData:(NSData *)data
{
  if (self.data.length + data.length > 256 * 1024) {
    self.failure = @"The host returned an oversized pairing response.";
    [task cancel];
  } else {
    [self.data appendData:data];
  }
}

- (void)URLSession:(NSURLSession *)session task:(NSURLSessionTask *)task didCompleteWithError:(NSError *)error
{
  NSHTTPURLResponse *response = (NSHTTPURLResponse *)task.response;
  if (self.failure || error || ![response isKindOfClass:[NSHTTPURLResponse class]]) {
    NSString *reason = self.failure ?: [NSString stringWithFormat:@"%@ Code=%ld", error.domain, (long)error.code];
    self.reject(@"PAIRING_FAILED", reason, error);
  } else {
    NSString *body = [[NSString alloc] initWithData:self.data encoding:NSUTF8StringEncoding];
    self.resolve(@{@"status": @(response.statusCode), @"body": body ?: @""});
  }
  [session finishTasksAndInvalidate];
}
@end

@interface BrazierTLSPinning : NSObject <RCTBridgeModule>
@end

@implementation BrazierTLSPinning

RCT_EXPORT_MODULE()

+ (BOOL)requiresMainQueueSetup
{
  return NO;
}

RCT_EXPORT_METHOD(postPairing:(NSString *)url body:(NSString *)body sha256:(NSString *)sha256
                  resolve:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject)
{
  NSURL *target = [NSURL URLWithString:url];
  if (![target.scheme.lowercaseString isEqualToString:@"https"] ||
      [target.path rangeOfString:@"^/api/v1/auth/pairings/[^/]+/(preview|claim)$" options:NSRegularExpressionSearch].location == NSNotFound ||
      [sha256 rangeOfString:@"^[0-9a-f]{64}$" options:NSRegularExpressionSearch].location == NSNotFound) {
    reject(@"PAIRING_FAILED", @"Invalid pairing request.", nil);
    return;
  }
  BrazierPairingRequest *delegate = [BrazierPairingRequest new];
  delegate.pin = sha256;
  delegate.resolve = resolve;
  delegate.reject = reject;
  delegate.data = [NSMutableData data];
  NSURLSessionConfiguration *config = [NSURLSessionConfiguration ephemeralSessionConfiguration];
  config.timeoutIntervalForResource = 15;
  config.URLCredentialStorage = nil;
  config.HTTPShouldSetCookies = NO;
  NSURLSession *session = [NSURLSession sessionWithConfiguration:config delegate:delegate delegateQueue:nil];
  NSMutableURLRequest *request = [NSMutableURLRequest requestWithURL:target];
  request.HTTPMethod = @"POST";
  [request setValue:@"application/json" forHTTPHeaderField:@"Content-Type"];
  request.HTTPBody = [body dataUsingEncoding:NSUTF8StringEncoding];
  [[session dataTaskWithRequest:request] resume];
}

RCT_EXPORT_METHOD(pin:(NSString *)hostAndPort sha256:(NSString *)sha256
                  resolve:(RCTPromiseResolveBlock)resolve reject:(RCTPromiseRejectBlock)reject)
{
  BrazierInstallChallengeHandlers();
  os_unfair_lock_lock(&BrazierPinsLock);
  BrazierPins[hostAndPort.lowercaseString] = sha256.lowercaseString;
  os_unfair_lock_unlock(&BrazierPinsLock);
  resolve(nil);
}

@end
