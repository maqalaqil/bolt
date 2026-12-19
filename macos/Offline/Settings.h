// Saved sizes of the Linux VM. They take effect at its next start.
#import <Foundation/Foundation.h>

// Large enough for everyday images. The file only takes the space in use.
enum { newDiskGiB = 64 };
typedef struct { NSInteger cpus, memoryGiB, swapGiB, diskGiB; } EngineSettings;

// Reads settings.json of the current folder. Zero means no saved value. The disk
// size is always set: new disks get the default and existing ones keep theirs.
EngineSettings engineSettings(void);
// Changes the named values, for example --cpus 4 --disk 100.
// Returns nil, or the reason why nothing was saved.
NSString *saveEngineSettings(int argc, char **argv);
NSDictionary *describeSettings(void);
