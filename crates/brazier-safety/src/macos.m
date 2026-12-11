// Independent of GPUI's render loop. Exit on Esc or loss of the parent's pipe.
#import <AppKit/AppKit.h>
#import <Carbon/Carbon.h>
#include <unistd.h>

static OSStatus stop(EventHandlerCallRef call, EventRef event, void *context) {
    (void)call; (void)event; (void)context;
    puts("ESC");
    fflush(stdout);
    [NSApp terminate:nil];
    return noErr;
}

int brazier_overlay(void) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        EventTypeSpec spec = { kEventClassKeyboard, kEventHotKeyPressed };
        EventHotKeyRef key = NULL;
        EventHotKeyID id = { 0x42525a52, 1 };
        if (InstallEventHandler(GetApplicationEventTarget(), stop, 1, &spec, NULL, NULL) != noErr ||
            RegisterEventHotKey(kVK_Escape, 0, id, GetApplicationEventTarget(), 0, &key) != noErr ||
            !NSScreen.mainScreen) return 1;

        NSRect screen = NSScreen.mainScreen.visibleFrame;
        NSRect bounds = NSMakeRect(NSMidX(screen) - 155, NSMaxY(screen) - 54, 310, 44);
        NSPanel *panel = [[NSPanel alloc] initWithContentRect:bounds
            styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel
            backing:NSBackingStoreBuffered defer:NO];
        panel.level = NSScreenSaverWindowLevel;
        panel.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces |
            NSWindowCollectionBehaviorFullScreenAuxiliary | NSWindowCollectionBehaviorStationary;
        panel.hidesOnDeactivate = NO;
        panel.ignoresMouseEvents = YES;
        panel.backgroundColor = NSColor.systemOrangeColor;
        NSTextField *label = [NSTextField labelWithString:@"Computer Use active  ·  Esc to stop"];
        label.frame = NSMakeRect(0, 12, 310, 22);
        label.alignment = NSTextAlignmentCenter;
        label.font = [NSFont boldSystemFontOfSize:14];
        label.textColor = NSColor.blackColor;
        [panel.contentView addSubview:label];
        [panel orderFrontRegardless];
        if (!panel.visible) return 1;

        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            char byte;
            while (read(STDIN_FILENO, &byte, 1) > 0) {}
            dispatch_async(dispatch_get_main_queue(), ^{ [NSApp terminate:nil]; });
        });
        dispatch_async(dispatch_get_main_queue(), ^{
            if (!panel.visible) [NSApp terminate:nil];
            else { puts("READY"); fflush(stdout); }
        });
        [NSApp run];
        UnregisterEventHotKey(key);
    }
    return 0;
}
