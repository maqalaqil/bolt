// Mac folders inside the Linux VM, at the same paths as on the Mac.
#import <Virtualization/Virtualization.h>

// The home folder of the user and the folders for temporary files.
NSArray<NSString *> *sharedFolders(void);
// Whether this Mac can run x86-64 Linux programs.
BOOL rosettaReady(void);
NSArray<VZDirectorySharingDeviceConfiguration *> *shareDevices(void);
// Kernel arguments that tell the guest where each share belongs.
NSString *shareArguments(void);

// Report changed paths below the shared folders, on the main queue. Linux
// does not notice changes that are made on the Mac side of a share.
void watchShares(void (^changed)(NSData *paths));
