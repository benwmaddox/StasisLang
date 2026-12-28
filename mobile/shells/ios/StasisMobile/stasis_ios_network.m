#import <UIKit/UIKit.h>

#include <stddef.h>
#include <stdint.h>
#include <string.h>

#include "stasis_mobile_aot_runtime.h"

/*
 * The pairing URL is native-only. It is copied out of the network host into
 * bounded native storage and presented through UIKit; it never enters Stasis
 * globals, snapshots, logs, analytics, or semantic frames.
 */
#if defined(STASIS_NETWORK_ENABLED) || defined(STASIS_NETWORK_CLIENT_ENABLED)
static UIWindow *stasis_mobile_active_window(void) {
    UIWindow *fallback = nil;
    for (UIScene *scene in UIApplication.sharedApplication.connectedScenes) {
        if (scene.activationState != UISceneActivationStateForegroundActive) {
            continue;
        }
        if (![scene isKindOfClass:[UIWindowScene class]]) {
            continue;
        }
        for (UIWindow *window in ((UIWindowScene *)scene).windows) {
            if (!window.rootViewController || window.hidden) continue;
            if (window.isKeyWindow) return window;
            if (!fallback) fallback = window;
        }
    }
    // The SDL app delegate also supports a single window without a scene manifest.
    id<UIApplicationDelegate> delegate = UIApplication.sharedApplication.delegate;
    if (!fallback && [delegate respondsToSelector:@selector(window)]) fallback = delegate.window;
    return fallback;
}
#endif

#if defined(STASIS_NETWORK_ENABLED)
static void stasis_copy_invite(NSString *invite) {
    [UIPasteboard.generalPasteboard setItems:@[@{@"public.utf8-plain-text":invite}]
        options:@{UIPasteboardOptionLocalOnly:@YES,
                  UIPasteboardOptionExpirationDate:[NSDate dateWithTimeIntervalSinceNow:120]}];
}
#endif

#if defined(STASIS_NETWORK_ENABLED) && !defined(STASIS_NETWORK_CLIENT_ENABLED)
void stasis_mobile_network_present_join_url(void) {
    char url[2048] = {0};
    int32_t length = stasis_mobile_network_copy_join_url(url, sizeof(url));
    if (length <= 0 || (size_t)length >= sizeof(url)) {
        memset(url, 0, sizeof(url));
        return;
    }
    NSString *joinURL = [[NSString alloc] initWithBytes:url
                                                  length:(NSUInteger)length
                                                encoding:NSUTF8StringEncoding];
    memset(url, 0, sizeof(url));
    if (joinURL == nil) {
        return;
    }
    dispatch_async(dispatch_get_main_queue(), ^{
        UIWindow *window = stasis_mobile_active_window();
        UIViewController *presenter = window.rootViewController;
        while (presenter.presentedViewController != nil) {
            presenter = presenter.presentedViewController;
        }
        if (presenter == nil) {
            return;
        }
        UIAlertController *alert = [UIAlertController
            alertControllerWithTitle:@"@STASIS_APP_NAME@"
                             message:joinURL
                      preferredStyle:UIAlertControllerStyleAlert];
        [alert addAction:[UIAlertAction actionWithTitle:@"Copy URL"
                                                  style:UIAlertActionStyleDefault
                                                handler:^(__unused UIAlertAction *action) {
            stasis_copy_invite(joinURL);
        }]];
        [alert addAction:[UIAlertAction actionWithTitle:@"Dismiss"
                                                  style:UIAlertActionStyleCancel
                                                handler:nil]];
        [presenter presentViewController:alert animated:YES completion:nil];
    });
}
#endif

#if defined(STASIS_NETWORK_CLIENT_ENABLED)
#import <arpa/inet.h>
#import <netinet/in.h>
#import <sys/socket.h>

// A discovered address is a hint, never a credential. Only accept a bare
// secret after the user selects and verifies the displayed private endpoint.
static int stasis_private_address(struct in_addr address) {
    uint32_t ip = ntohl(address.s_addr);
    return (ip >> 24) == 10 || (ip >> 20) == 0xac1 || (ip >> 16) == 0xc0a8;
}

// Parse the exact byte representation consumed by the native TCP client.
// Do not let a general URL parser normalize escaping, userinfo or path aliases.
static int stasis_valid_invite(const char *url, size_t length, const char *endpoint) {
    if (!url || length > 512 || strlen(url) != length || strncmp(url, "http://", 7)) return 0;
    const char *authority = url + 7;
    const char *colon = strchr(authority, ':');
    if (!colon || colon == authority || colon - authority >= INET_ADDRSTRLEN) return 0;
    char host[INET_ADDRSTRLEN] = {0};
    memcpy(host, authority, (size_t)(colon - authority));
    struct in_addr ip;
    char canonical[INET_ADDRSTRLEN];
    if (inet_pton(AF_INET, host, &ip) != 1 || !stasis_private_address(ip) ||
        !inet_ntop(AF_INET, &ip, canonical, sizeof(canonical)) || strcmp(host, canonical)) return 0;

    const char *p = colon + 1;
    if (*p < '1' || *p > '9') return 0;
    unsigned port = 0;
    while (*p >= '0' && *p <= '9') {
        port = port * 10 + (unsigned)(*p++ - '0');
        if (port > 65535) return 0;
    }
    size_t addressLength = (size_t)(p - authority);
    if (endpoint && (strlen(endpoint) != addressLength || memcmp(endpoint, authority, addressLength))) return 0;
    if (strncmp(p, "/#secret=", 9)) return 0;
    const char *secret = p + 9;
    return strlen(secret) == 64 && strspn(secret, "0123456789abcdefABCDEF") == 64;
}

static NSString *stasis_invite(NSString *input, NSString *endpoint) {
    NSString *value = [input stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet];
    if (!value.length || value.length > 512) return nil;
    if (endpoint && value.length == 64) {
        value = [NSString stringWithFormat:@"http://%@/#secret=%@", endpoint, value];
    }
    size_t length = [value lengthOfBytesUsingEncoding:NSUTF8StringEncoding];
    return stasis_valid_invite(value.UTF8String, length, endpoint.UTF8String) ? value : nil;
}

static NSString *const StasisService = @"_stasis._tcp.";

#if defined(STASIS_NETWORK_ENABLED)
#import <ifaddrs.h>
#import <net/if.h>

static uint32_t stasis_host_ipv4(const struct ifaddrs *entry) {
    if (!entry->ifa_addr || entry->ifa_addr->sa_family != AF_INET ||
        (entry->ifa_flags & (IFF_UP | IFF_RUNNING | IFF_LOOPBACK)) != (IFF_UP | IFF_RUNNING)) return 0;
    struct in_addr ip = ((const struct sockaddr_in *)entry->ifa_addr)->sin_addr;
    return stasis_private_address(ip) ? ntohl(ip.s_addr) : 0;
}

static NSArray<NSNumber *> *stasis_host_addresses(const struct ifaddrs *interfaces) {
    NSMutableSet<NSNumber *> *addresses = [NSMutableSet set];
    for (const struct ifaddrs *entry = interfaces; entry; entry = entry->ifa_next) {
        uint32_t address = stasis_host_ipv4(entry);
        if (address) [addresses addObject:@(address)];
    }
    return [addresses.allObjects sortedArrayUsingSelector:@selector(compare:)];
}
#endif

@interface StasisLocalPlay : NSObject <NSNetServiceBrowserDelegate, NSNetServiceDelegate>
@property(nonatomic, strong) UIButton *button;
@property(nonatomic, weak) UIAlertController *dialog;
@property(nonatomic, strong) NSNetServiceBrowser *browser;
@property(nonatomic, strong) NSMutableArray<NSNetService *> *services;
@property(nonatomic, strong) NSNetService *resolver;
@property(nonatomic, strong) NSNetService *publisher;
@property(nonatomic, copy) NSString *serviceName;
@property(nonatomic) int32_t hostPort;
@property(nonatomic) int32_t role;
@property(nonatomic) BOOL pending;
@end

@implementation StasisLocalPlay

+ (instancetype)shared {
    static StasisLocalPlay *instance;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        instance = [StasisLocalPlay new];
        NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
        [center addObserver:instance selector:@selector(activate:)
                       name:UIApplicationDidBecomeActiveNotification object:nil];
        [center addObserver:instance selector:@selector(background:)
                       name:UIApplicationDidEnterBackgroundNotification object:nil];
        [center addObserver:instance selector:@selector(cover:)
                       name:UIApplicationWillResignActiveNotification object:nil];
    });
    return instance;
}

- (void)activate:(NSNotification *)notification {
    if (UIApplication.sharedApplication.applicationState != UIApplicationStateActive) return;
    UIWindow *window = stasis_mobile_active_window();
    if (!window) return;
    if (!self.button) {
        UIButtonConfiguration *style = [UIButtonConfiguration filledButtonConfiguration];
        style.image = [UIImage systemImageNamed:@"wifi"];
        style.cornerStyle = UIButtonConfigurationCornerStyleCapsule;
        self.button = [UIButton buttonWithConfiguration:style primaryAction:nil];
        self.button.accessibilityLabel = @"Local multiplayer";
        [self.button addTarget:self action:@selector(menu) forControlEvents:UIControlEventTouchUpInside];
        self.button.translatesAutoresizingMaskIntoConstraints = NO;
    }
    if (self.button.superview != window) {
        [window addSubview:self.button];
        [NSLayoutConstraint activateConstraints:@[
            [self.button.topAnchor constraintEqualToAnchor:window.safeAreaLayoutGuide.topAnchor constant:4],
            [self.button.trailingAnchor constraintEqualToAnchor:window.safeAreaLayoutGuide.trailingAnchor constant:-4],
            [self.button.widthAnchor constraintEqualToConstant:48],
            [self.button.heightAnchor constraintEqualToConstant:44]
        ]];
    }
    self.dialog.view.hidden = NO;
    [self advertise];
}

- (void)cover:(NSNotification *)notification {
    // Keep credentials out of app-switcher snapshots, including while UIKit
    // is handing off to a system permission prompt.
    self.dialog.view.hidden = YES;
}

- (void)stopBrowsing {
    self.browser.delegate = nil;
    [self.browser stop];
    self.browser = nil;
    self.resolver.delegate = nil;
    [self.resolver stop];
    self.resolver = nil;
    self.button.enabled = !self.pending;
    self.services = nil;
}

- (void)background:(NSNotification *)notification {
    [self stopBrowsing];
    self.publisher.delegate = nil;
    [self.publisher stop];
    self.publisher = nil;
    self.dialog.textFields.firstObject.text = @"";
    [self.dialog dismissViewControllerAnimated:NO completion:nil];
    self.dialog = nil;
}

- (UIAlertController *)alert:(NSString *)title message:(NSString *)message {
    return [UIAlertController alertControllerWithTitle:title message:message preferredStyle:UIAlertControllerStyleAlert];
}

- (void)show:(UIAlertController *)alert completion:(void (^)(void))completion {
    if (UIApplication.sharedApplication.applicationState == UIApplicationStateBackground) return;
    UIViewController *root = stasis_mobile_active_window().rootViewController;
    // A previous action may still be animating out. Wait for UIKit so the
    // next prompt is presented exactly once.
    UIViewController *current = root.presentedViewController;
    if (current.isBeingDismissed && current.transitionCoordinator) {
        BOOL scheduled = [current.transitionCoordinator animateAlongsideTransition:nil
            completion:^(id<UIViewControllerTransitionCoordinatorContext> context) {
                dispatch_async(dispatch_get_main_queue(), ^{
                    [self show:alert completion:completion];
                });
            }];
        if (scheduled) return;
    }
    if (!root || current) return;
    self.dialog = alert;
    [root presentViewController:alert animated:YES completion:completion];
}

- (void)show:(UIAlertController *)alert {
    [self show:alert completion:nil];
}

- (void)notice:(NSString *)message {
    UIAlertController *alert = [self alert:@"Local multiplayer" message:message];
    [alert addAction:[UIAlertAction actionWithTitle:@"OK" style:UIAlertActionStyleCancel handler:nil]];
    [self show:alert];
}

- (void)requestStatus:(int32_t)status {
    if (status != 0) {
        [self notice:@"The session is busy. Try again."];
        return;
    }
    self.pending = YES;
    self.button.enabled = NO;
}

- (void)request:(int32_t)role invite:(NSString *)url {
    if (self.pending) return;
    [self requestStatus:stasis_mobile_lan_request(role, url.UTF8String,
        [url lengthOfBytesUsingEncoding:NSUTF8StringEncoding])];
}

#if defined(STASIS_NETWORK_ENABLED)
- (void)hostAt:(uint32_t)address {
    if (!self.pending) [self requestStatus:stasis_mobile_lan_request_host(address)];
}

- (void)chooseHostAddress {
    struct ifaddrs *interfaces = NULL;
    if (getifaddrs(&interfaces) != 0) {
        [self notice:@"Could not read network addresses. Check Wi-Fi and try again."];
        return;
    }
    NSArray<NSNumber *> *addresses = stasis_host_addresses(interfaces);
    freeifaddrs(interfaces);
    if (!addresses.count) {
        [self notice:@"Hosting requires a private IPv4 Wi-Fi network."];
        return;
    }
    if (addresses.count == 1) {
        [self hostAt:addresses.firstObject.unsignedIntValue];
        return;
    }
    UIAlertController *alert = [self alert:@"Choose host address"
        message:@"Select this device’s IP address on the Wi-Fi network you share with your partner. You can check it in Settings → Wi-Fi."];
    for (NSNumber *number in addresses) {
        uint32_t address = number.unsignedIntValue;
        struct in_addr ip = {.s_addr = htonl(address)};
        char label[INET_ADDRSTRLEN];
        if (!inet_ntop(AF_INET, &ip, label, sizeof(label))) continue;
        [alert addAction:[UIAlertAction actionWithTitle:[NSString stringWithUTF8String:label]
            style:UIAlertActionStyleDefault handler:^(UIAlertAction *action) {
                [self hostAt:address];
            }]];
    }
    [alert addAction:[UIAlertAction actionWithTitle:@"Cancel" style:UIAlertActionStyleCancel handler:nil]];
    [self show:alert];
}
#endif

- (void)enterInvite:(NSString *)endpoint {
    NSString *hint = endpoint ?
        [NSString stringWithFormat:@"Check %@ against your host before entering their invite or secret. Nearby names can be imitated.", endpoint] :
        @"Paste a private invite URL from someone you trust on this Wi-Fi network.";
    UIAlertController *alert = [self alert:@"Join game" message:hint];
    [alert addTextFieldWithConfigurationHandler:^(UITextField *field) {
        field.placeholder = endpoint ? @"Invite URL or secret" : @"Invite URL";
        field.secureTextEntry = YES;
        field.autocapitalizationType = UITextAutocapitalizationTypeNone;
        field.autocorrectionType = UITextAutocorrectionTypeNo;
        field.keyboardType = UIKeyboardTypeASCIICapable;
    }];
    UITextField *field = alert.textFields.firstObject;
    [alert addAction:[UIAlertAction actionWithTitle:@"Join" style:UIAlertActionStyleDefault handler:^(UIAlertAction *action) {
        NSString *invite = stasis_invite(field.text, endpoint);
        field.text = @"";
        if (!invite) {
            [self notice:@"Check the private invite and host address, then try again."];
            return;
        }
        [self request:STASIS_LAN_JOIN invite:invite];
    }]];
    [alert addAction:[UIAlertAction actionWithTitle:@"Cancel" style:UIAlertActionStyleCancel handler:nil]];
    [self show:alert];
}


- (void)menu {
    if (self.pending || self.dialog || self.resolver) return;
    NSString *message = self.role == STASIS_LAN_HOST ? @"Hosting on this Wi-Fi network." :
        self.role == STASIS_LAN_JOIN ? @"Guest session started." :
        @"Use the same trusted Wi-Fi network. Your host must share an invite privately.";
    UIAlertController *alert = [self alert:@"Local multiplayer" message:message];
#if defined(STASIS_NETWORK_ENABLED)
    if (self.role != STASIS_LAN_JOIN) {
        [alert addAction:[UIAlertAction actionWithTitle:self.role == STASIS_LAN_HOST ? @"Share invite" : @"Host game"
            style:UIAlertActionStyleDefault handler:^(UIAlertAction *action) {
                if (self.role == STASIS_LAN_HOST) [self request:STASIS_LAN_HOST invite:nil];
                else [self chooseHostAddress];
            }]];
    }
#endif
    if (self.role == STASIS_LAN_OFFLINE) {
        [alert addAction:[UIAlertAction actionWithTitle:@"Find nearby games" style:UIAlertActionStyleDefault
            handler:^(UIAlertAction *action) { [self browse]; }]];
        [alert addAction:[UIAlertAction actionWithTitle:@"Enter invite URL" style:UIAlertActionStyleDefault
            handler:^(UIAlertAction *action) { [self enterInvite:nil]; }]];
    } else {
        [alert addAction:[UIAlertAction actionWithTitle:@"End session" style:UIAlertActionStyleDestructive
            handler:^(UIAlertAction *action) { [self request:STASIS_LAN_OFFLINE invite:nil]; }]];
    }
    [alert addAction:[UIAlertAction actionWithTitle:@"Close" style:UIAlertActionStyleCancel handler:nil]];
    [self show:alert];
}

- (void)browse {
    UIAlertController *alert = [self alert:@"Nearby games" message:@"Looking for hosts on this Wi-Fi network…"];
    [alert addAction:[UIAlertAction actionWithTitle:@"Enter invite URL" style:UIAlertActionStyleDefault
        handler:^(UIAlertAction *action) {
            [self stopBrowsing];
            [self enterInvite:nil];
        }]];
    [alert addAction:[UIAlertAction actionWithTitle:@"Cancel" style:UIAlertActionStyleCancel
        handler:^(UIAlertAction *action) { [self stopBrowsing]; }]];
    [self show:alert completion:^{
        if (self.dialog != alert || alert.isBeingDismissed) return;
        self.services = [NSMutableArray array];
        self.browser = [NSNetServiceBrowser new];
        self.browser.delegate = self;
        [self.browser searchForServicesOfType:StasisService inDomain:@"local."];
    }];
}

- (void)netServiceBrowser:(NSNetServiceBrowser *)browser didNotSearch:(NSDictionary *)error {
    if (browser != self.browser) return;
    [self stopBrowsing];
    self.dialog.message = @"Discovery unavailable. Check Local Network access in Settings or enter an invite URL.";
}

- (void)netServiceBrowser:(NSNetServiceBrowser *)browser didFindService:(NSNetService *)service
               moreComing:(BOOL)more {
    if (browser != self.browser || ![service.name hasPrefix:@"Stasis "] ||
        self.dialog.actions.count >= 26 || [self.services containsObject:service]) return;
    [self.services addObject:service];
    self.dialog.message = @"Choose a host, then check its address with your partner.";
    [self.dialog addAction:[UIAlertAction actionWithTitle:service.name style:UIAlertActionStyleDefault
        handler:^(UIAlertAction *action) {
            BOOL available = [self.services containsObject:service];
            [self stopBrowsing];
            if (!available) {
                [self notice:@"That host is no longer available."];
                return;
            }
            self.resolver = service;
            self.button.enabled = NO;
            service.delegate = self;
            [service resolveWithTimeout:5.0];
        }]];
}

- (void)netServiceBrowser:(NSNetServiceBrowser *)browser didRemoveService:(NSNetService *)service
               moreComing:(BOOL)more {
    if (browser != self.browser || ![self.services containsObject:service]) return;
    [self.services removeObject:service];
    for (UIAlertAction *action in self.dialog.actions) {
        if ([action.title isEqualToString:service.name] && action.style == UIAlertActionStyleDefault) {
            action.enabled = NO;
        }
    }
}

- (void)netService:(NSNetService *)service didNotResolve:(NSDictionary *)error {
    if (service != self.resolver) return;
    [self stopBrowsing];
    [self notice:@"Host unavailable. Try the private invite URL instead."];
}

- (void)netServiceDidResolveAddress:(NSNetService *)service {
    if (service != self.resolver) return;
    NSString *endpoint = nil;
    for (NSData *data in service.addresses) {
        if (data.length < sizeof(struct sockaddr_in)) continue;
        struct sockaddr_in address;
        [data getBytes:&address length:sizeof(address)];
        if (address.sin_family != AF_INET || !stasis_private_address(address.sin_addr) ||
            service.port < 1 || service.port > 65535) continue;
        char ip[INET_ADDRSTRLEN];
        if (inet_ntop(AF_INET, &address.sin_addr, ip, sizeof(ip))) {
            endpoint = [NSString stringWithFormat:@"%s:%ld", ip, (long)service.port];
            break;
        }
    }
    [self stopBrowsing];
    if (endpoint) [self enterInvite:endpoint];
    else [self notice:@"No private IPv4 address found. Try the private invite URL."];
}

- (void)advertise {
#if defined(STASIS_NETWORK_ENABLED)
    if (self.hostPort && !self.publisher && UIApplication.sharedApplication.applicationState == UIApplicationStateActive) {
        self.publisher = [[NSNetService alloc] initWithDomain:@"local." type:StasisService
            name:self.serviceName port:self.hostPort];
        self.publisher.delegate = self;
        [self.publisher publish];
    }
#endif
}

- (void)netServiceDidPublish:(NSNetService *)service {
    if (service != self.publisher) return;
    // Bonjour may rename a service to resolve a name collision.
    if ([self.dialog.title isEqualToString:self.serviceName]) self.dialog.title = service.name;
    self.serviceName = service.name;
}

- (void)netService:(NSNetService *)service didNotPublish:(NSDictionary *)error {
    if (service != self.publisher) return;
    self.publisher = nil;
    if ([self.dialog.title isEqualToString:self.serviceName]) {
        self.dialog.title = @"Discovery unavailable. Share the URL privately.";
    }
}

- (void)result:(int32_t)role status:(int32_t)status invite:(NSString *)url {
    self.pending = NO;
    self.button.enabled = YES;
    self.role = status == 0 ? role : STASIS_LAN_OFFLINE;
    if (self.role != STASIS_LAN_HOST) {
        self.publisher.delegate = nil;
        [self.publisher stop];
        self.publisher = nil;
        self.hostPort = 0;
        self.serviceName = nil;
    }
    if (status != 0) {
        [self notice:@"Could not start local play. Check Wi-Fi, Local Network access and the invite."];
        return;
    }
#if defined(STASIS_NETWORK_ENABLED)
    if (role == STASIS_LAN_HOST) {
        if (!stasis_invite(url, nil)) {
            [self request:STASIS_LAN_OFFLINE invite:nil];
            [self notice:@"Hosting requires a private IPv4 Wi-Fi network."];
            return;
        }
        NSURLComponents *parts = [NSURLComponents componentsWithString:url];
        self.hostPort = parts.port.intValue;
        if (!self.serviceName) self.serviceName = [@"Stasis " stringByAppendingString:[NSUUID.UUID.UUIDString substringToIndex:6]];
        [self advertise];
        NSString *message = [NSString stringWithFormat:@"%@:%@\nShare only with your partner. Copies expire in two minutes.", parts.host, parts.port];
        UIAlertController *alert = [self alert:self.serviceName message:message];
        [alert addAction:[UIAlertAction actionWithTitle:@"Copy invite URL" style:UIAlertActionStyleDefault
            handler:^(UIAlertAction *action) { stasis_copy_invite(url); }]];
        [alert addAction:[UIAlertAction actionWithTitle:@"Show private secret" style:UIAlertActionStyleDefault
            handler:^(UIAlertAction *action) {
                [self notice:[parts.fragment substringFromIndex:7]];
            }]];
        [alert addAction:[UIAlertAction actionWithTitle:@"Done" style:UIAlertActionStyleCancel handler:nil]];
        [self show:alert];
    }
#endif
}
@end

// Called from the shared game loop. The URL pointer expires on return.
void stasis_mobile_lan_present(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        [[StasisLocalPlay shared] activate:nil];
    });
}

void stasis_mobile_lan_result(int32_t role, int32_t status, const char *join_url) {
    NSString *url = join_url ? [NSString stringWithUTF8String:join_url] : nil;
    dispatch_async(dispatch_get_main_queue(), ^{
        [[StasisLocalPlay shared] result:role status:status invite:url];
    });
}
#endif
