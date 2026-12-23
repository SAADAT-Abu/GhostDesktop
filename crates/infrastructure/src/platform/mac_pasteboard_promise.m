/**
 * @file crates/infrastructure/src/platform/mac_pasteboard_promise.m
 * @brief Lazy file promises for the macOS pasteboard, with changeCount protection against reading our own data.
 *
 *
 * @author kongweiguang
 */

#import <AppKit/AppKit.h>
#import <Foundation/Foundation.h>

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

typedef bool (*GhostDeskPromiseResolveFn)(
    const void *rust_ctx,
    uint64_t offer_id,
    size_t item_index,
    char *out_utf8_path,
    size_t out_cap);

typedef void (*GhostDeskPromiseReleaseCtxFn)(void *rust_ctx);

static NSPasteboardType const kGhostDeskTransientType = @"org.nspasteboard.TransientType";
static NSPasteboardType const kGhostDeskOriginType = @"GhostDeskVirtualClipboardOrigin";

@interface GhostDeskPasteboardPromiseProvider : NSObject <NSPasteboardItemDataProvider> {
  uint64_t _offerId;
  NSArray<NSPasteboardItem *> *_items;
  void *_rustCtx;
  GhostDeskPromiseResolveFn _resolveFn;
  GhostDeskPromiseReleaseCtxFn _releaseCtxFn;
  NSLock *_lock;
  BOOL _withdrawn;
}

@property(nonatomic, readonly) NSArray<NSPasteboardItem *> *items;

- (instancetype)initWithOfferId:(uint64_t)offerId
                      itemCount:(size_t)itemCount
                        rustCtx:(void *)rustCtx
                      resolveFn:(GhostDeskPromiseResolveFn)resolveFn
                   releaseCtxFn:(GhostDeskPromiseReleaseCtxFn)releaseCtxFn;
- (void)withdraw;
@end

@implementation GhostDeskPasteboardPromiseProvider

- (NSArray<NSPasteboardItem *> *)items {
  [_lock lock];
  NSArray<NSPasteboardItem *> *snapshot = _items;
  [_lock unlock];
  return snapshot;
}

- (instancetype)initWithOfferId:(uint64_t)offerId
                      itemCount:(size_t)itemCount
                        rustCtx:(void *)rustCtx
                      resolveFn:(GhostDeskPromiseResolveFn)resolveFn
                   releaseCtxFn:(GhostDeskPromiseReleaseCtxFn)releaseCtxFn {
  self = [super init];
  if (self) {
    _offerId = offerId;
    _rustCtx = rustCtx;
    _resolveFn = resolveFn;
    _releaseCtxFn = releaseCtxFn;
    _lock = [[NSLock alloc] init];
    _withdrawn = NO;

    NSMutableArray<NSPasteboardItem *> *arr =
        [NSMutableArray arrayWithCapacity:(NSUInteger)itemCount];
    NSData *emptyMarker = [NSData data];
    for (size_t i = 0; i < itemCount; i++) {
      NSPasteboardItem *item = [[NSPasteboardItem alloc] init];
      [item setDataProvider:self forTypes:@[ NSPasteboardTypeFileURL ]];
      [item setData:emptyMarker forType:kGhostDeskTransientType];
      [item setData:emptyMarker forType:kGhostDeskOriginType];
      [arr addObject:item];
    }
    _items = [arr copy];
  }
  return self;
}

- (void)withdraw {
  [_lock lock];
  _withdrawn = YES;
  _items = nil;
  [_lock unlock];
}

- (BOOL)isWithdrawn {
  [_lock lock];
  BOOL w = _withdrawn;
  [_lock unlock];
  return w;
}

- (void)pasteboard:(nullable NSPasteboard *)pasteboard
                  item:(NSPasteboardItem *)item
    provideDataForType:(NSPasteboardType)type {
  (void)pasteboard;
  if (![type isEqualToString:NSPasteboardTypeFileURL] || _resolveFn == NULL ||
      _rustCtx == NULL) {
    return;
  }
  NSUInteger idx = NSNotFound;
  [_lock lock];
  if (!_withdrawn && _items != nil) {
    idx = [_items indexOfObjectIdenticalTo:item];
  }
  [_lock unlock];
  if (idx == NSNotFound) {
    return;
  }

  __block BOOL finished = NO;
  __block BOOL ok = NO;
  __block NSString *resolvedPath = nil;
  NSLock *doneLock = [[NSLock alloc] init];
  GhostDeskPasteboardPromiseProvider *strongSelf = self;

  dispatch_async(
      dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        char pathBuf[4096];
        memset(pathBuf, 0, sizeof(pathBuf));
        BOOL res = strongSelf->_resolveFn(strongSelf->_rustCtx, strongSelf->_offerId,
                                          (size_t)idx, pathBuf, sizeof(pathBuf));
        NSString *str = nil;
        if (res && pathBuf[0] != '\0') {
          str = [NSString stringWithUTF8String:pathBuf];
        }
        [doneLock lock];
        ok = (str != nil);
        resolvedPath = str;
        finished = YES;
        [doneLock unlock];
      });

  while (true) {
    if ([self isWithdrawn]) {
      return;
    }
    [doneLock lock];
    BOOL isDone = finished;
    [doneLock unlock];
    if (isDone) {
      break;
    }
    if ([NSThread isMainThread]) {
      if (![[NSRunLoop currentRunLoop]
              runMode:NSDefaultRunLoopMode
           beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.02]]) {
        [NSThread sleepForTimeInterval:0.015];
      }
    } else {
      [NSThread sleepForTimeInterval:0.015];
    }
  }

  if (ok && resolvedPath != nil && ![self isWithdrawn]) {
    NSURL *fileUrl = [NSURL fileURLWithPath:resolvedPath];
    if (fileUrl != nil && fileUrl.absoluteString != nil) {
      [item setString:fileUrl.absoluteString forType:NSPasteboardTypeFileURL];
    }
  }
}

- (void)pasteboardFinishedWithDataProvider:(NSPasteboard *)pasteboard {
  (void)pasteboard;
}

- (void)dealloc {
  if (_releaseCtxFn != NULL && _rustCtx != NULL) {
    void *ctx = _rustCtx;
    _rustCtx = NULL;
    _releaseCtxFn(ctx);
  }
}

@end

static void ghostdesk_mac_pb_run_on_main(dispatch_block_t block) {
  if ([NSThread isMainThread] || NSApp == nil) {
    @autoreleasepool {
      block();
    }
  } else {
    dispatch_sync(dispatch_get_main_queue(), ^{
      @autoreleasepool {
        block();
      }
    });
  }
}

void *ghostdesk_mac_pb_promise_mount(
    uint64_t offer_id,
    size_t top_item_count,
    void *rust_ctx,
    GhostDeskPromiseResolveFn resolve_fn,
    GhostDeskPromiseReleaseCtxFn release_ctx_fn,
    int64_t *out_change_count) {
  if (top_item_count == 0 || rust_ctx == NULL || resolve_fn == NULL) {
    if (release_ctx_fn != NULL && rust_ctx != NULL) {
      release_ctx_fn(rust_ctx);
    }
    return NULL;
  }

  __block void *retainedHandle = NULL;
  __block int64_t newChangeCount = -1;
  ghostdesk_mac_pb_run_on_main(^{
    GhostDeskPasteboardPromiseProvider *provider =
        [[GhostDeskPasteboardPromiseProvider alloc] initWithOfferId:offer_id
                                                       itemCount:top_item_count
                                                         rustCtx:rust_ctx
                                                       resolveFn:resolve_fn
                                                    releaseCtxFn:release_ctx_fn];
    NSPasteboard *pb = [NSPasteboard generalPasteboard];
    [pb clearContents];
    BOOL ok = [pb writeObjects:provider.items];
    if (ok) {
      newChangeCount = (int64_t)[pb changeCount];
      retainedHandle = (__bridge_retained void *)provider;
    } else {
      [provider withdraw];
    }
  });

  if (out_change_count != NULL) {
    *out_change_count = newChangeCount;
  }
  return retainedHandle;
}

int64_t ghostdesk_mac_pb_promise_withdraw(
    void *provider_handle,
    int64_t expected_change_count) {
  if (provider_handle == NULL) {
    return -1;
  }
  __block int64_t afterClearCount = -1;
  ghostdesk_mac_pb_run_on_main(^{
    GhostDeskPasteboardPromiseProvider *provider =
        (__bridge_transfer GhostDeskPasteboardPromiseProvider *)provider_handle;
    [provider withdraw];
    if (expected_change_count >= 0) {
      NSPasteboard *pb = [NSPasteboard generalPasteboard];
      if ((int64_t)[pb changeCount] == expected_change_count) {
        [pb clearContents];
        afterClearCount = (int64_t)[pb changeCount];
      }
    }
  });
  return afterClearCount;
}

size_t ghostdesk_mac_pb_read_local_file_paths(
    int64_t skip_own_change_count,
    char *out_buf,
    size_t out_cap) {
  if (out_buf == NULL || out_cap == 0) {
    return 0;
  }
  __block size_t written = 0;
  ghostdesk_mac_pb_run_on_main(^{
    NSPasteboard *pb = [NSPasteboard generalPasteboard];
    int64_t cc = (int64_t)[pb changeCount];
    if (skip_own_change_count >= 0 && cc == skip_own_change_count) {
      return;
    }
    NSPasteboardType marker = [pb availableTypeFromArray:@[
      kGhostDeskOriginType,
      kGhostDeskTransientType,
      @"org.nspasteboard.ConcealedType",
      @"org.nspasteboard.AutoGeneratedType"
    ]];
    if (marker != nil) {
      return;
    }
    NSDictionary *opts = @{NSPasteboardURLReadingFileURLsOnlyKey : @YES};
    NSArray<NSURL *> *urls =
        [pb readObjectsForClasses:@[ [NSURL class] ] options:opts];
    if (urls == nil || urls.count == 0) {
      return;
    }
    NSMutableString *joined = [NSMutableString string];
    for (NSURL *u in urls) {
      NSString *p = u.path;
      if (p != nil && p.length > 0) {
        if (joined.length > 0) {
          [joined appendString:@"\n"];
        }
        [joined appendString:p];
      }
    }
    const char *utf8 = [joined UTF8String];
    if (utf8 != NULL) {
      size_t len = strlen(utf8);
      if (len + 1 <= out_cap) {
        memcpy(out_buf, utf8, len + 1);
        written = len;
      }
    }
  });
  return written;
}
