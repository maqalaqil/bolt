#import "Share.h"
#import <CoreServices/CoreServices.h>
#include <sys/stat.h>
#include <unistd.h>

enum { batchLimit = 60000 };

// Only an installed Rosetta is used. Installing it needs the user's consent,
// so without it x86-64 images report that they cannot run.
BOOL rosettaReady(void) {
    return VZLinuxRosettaDirectoryShare.availability == VZLinuxRosettaAvailabilityInstalled;
}

NSArray<NSString *> *sharedFolders(void) {
    NSMutableArray *folders = [NSMutableArray array];
    for (NSString *path in @[NSHomeDirectory(), @"/private/tmp", @"/private/var/folders"]) {
        char real[PATH_MAX];
        BOOL safe = [path rangeOfCharacterFromSet:
            [NSCharacterSet characterSetWithCharactersInString:@" ,\"\\\n"]].location == NSNotFound;
        if (safe && realpath(path.fileSystemRepresentation, real)) [folders addObject:@(real)];
    }
    return folders;
}

NSArray<VZDirectorySharingDeviceConfiguration *> *shareDevices(void) {
    NSMutableArray *devices = [NSMutableArray array];
    NSUInteger index = 0;
    for (NSString *path in sharedFolders()) {
        VZVirtioFileSystemDeviceConfiguration *device = [[VZVirtioFileSystemDeviceConfiguration alloc]
            initWithTag:[NSString stringWithFormat:@"mac%lu", (unsigned long)index++]];
        VZSharedDirectory *folder = [[VZSharedDirectory alloc] initWithURL:[NSURL fileURLWithPath:path] readOnly:NO];
        device.share = [[VZSingleDirectoryShare alloc] initWithDirectory:folder];
        [devices addObject:device];
    }
    if (rosettaReady()) {
        VZVirtioFileSystemDeviceConfiguration *device =
            [[VZVirtioFileSystemDeviceConfiguration alloc] initWithTag:@"rosetta"];
        device.share = [[VZLinuxRosettaDirectoryShare alloc] initWithError:nil];
        if (device.share) [devices addObject:device];
    }
    return devices;
}

NSString *shareArguments(void) {
    // The engine runs with the numeric ID of the Mac user, so both sides agree
    // on who owns a shared file.
    return [NSString stringWithFormat:@" bolt.user=%u:%u bolt.shares=%@%@", getuid(), getgid(),
            [sharedFolders() componentsJoinedByString:@","], rosettaReady() ? @" bolt.rosetta" : @""];
}

static void (^report)(NSData *);

static void received(ConstFSEventStreamRef stream, void *info, size_t count, void *eventPaths,
                     const FSEventStreamEventFlags flags[], const FSEventStreamEventId ids[]) {
    (void)stream; (void)info; (void)ids;
    const FSEventStreamEventFlags content = kFSEventStreamEventFlagItemCreated | kFSEventStreamEventFlagItemRemoved
        | kFSEventStreamEventFlagItemRenamed | kFSEventStreamEventFlagItemModified
        | kFSEventStreamEventFlagMustScanSubDirs | kFSEventStreamEventFlagItemInodeMetaMod | kFSEventStreamEventFlagItemChangeOwner;
    char **paths = eventPaths;
    NSMutableData *batch = [NSMutableData data];
    for (size_t i = 0; i < count; ++i) {
        size_t length = strlen(paths[i]) + 1;
        if (!(flags[i] & content) || length > PATH_MAX) continue;
        if (batch.length + length > batchLimit) { report(batch); batch = [NSMutableData data]; }
        [batch appendBytes:paths[i] length:length];
    }
    if (batch.length) report(batch);
}

void watchShares(void (^changed)(NSData *)) {
    report = [changed copy];
    FSEventStreamRef stream = FSEventStreamCreate(NULL, received, NULL, (__bridge CFArrayRef)sharedFolders(),
        kFSEventStreamEventIdSinceNow, 0.02,
        kFSEventStreamCreateFlagFileEvents | kFSEventStreamCreateFlagNoDefer | kFSEventStreamCreateFlagIgnoreSelf);
    if (!stream) return;
    FSEventStreamSetDispatchQueue(stream, dispatch_get_main_queue());
    if (!FSEventStreamStart(stream)) fprintf(stderr, "Bolt Linux: file changes on this Mac will not reach containers.\n");
}
