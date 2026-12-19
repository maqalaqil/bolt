#import "Settings.h"
#import <Virtualization/Virtualization.h>
#include <sys/stat.h>

static NSString *const file = @"settings.json";

// The limits match those of the desktop app, except for the disks.
static const struct { const char *option; NSString *name; NSInteger least, most; } fields[] = {
    {"--cpus", @"cpus", 1, 16},
    {"--memory", @"memoryGiB", 1, 32},
    {"--swap", @"swapGiB", 0, 64},
    {"--disk", @"diskGiB", 4, 2048},
};
enum { fieldCount = sizeof fields / sizeof *fields };

static NSDictionary *saved(void) {
    NSData *data = [NSData dataWithContentsOfFile:file];
    id value = data ? [NSJSONSerialization JSONObjectWithData:data options:0 error:nil] : nil;
    NSMutableDictionary *result = [NSMutableDictionary dictionary];
    if (![value isKindOfClass:NSDictionary.class]) return result;
    for (int i = 0; i < fieldCount; ++i) {
        id number = value[fields[i].name];
        if (![number isKindOfClass:NSNumber.class]) continue;
        NSInteger amount = [number integerValue];
        if (amount >= fields[i].least && amount <= fields[i].most) result[fields[i].name] = @(amount);
    }
    return result;
}

static NSInteger diskGiB(NSDictionary *values) {
    struct stat disk;
    NSInteger present = lstat("images.ext4", &disk) ? 0 : (NSInteger)(disk.st_size >> 30);
    NSInteger chosen = [values[@"diskGiB"] integerValue];
    return MAX(present, chosen) ?: newDiskGiB;
}

NSDictionary *describeSettings(void) {
    NSMutableDictionary *values = [saved() mutableCopy];
    values[@"diskGiB"] = @(diskGiB(values));
    return values;
}

EngineSettings engineSettings(void) {
    NSDictionary *values = saved();
    return (EngineSettings){[values[@"cpus"] integerValue], [values[@"memoryGiB"] integerValue],
                            [values[@"swapGiB"] integerValue], diskGiB(values)};
}

static NSInteger allowed(int field) {
    if (field == 0) return MIN(fields[0].most, (NSInteger)VZVirtualMachineConfiguration.maximumAllowedCPUCount);
    if (field == 1) return MIN(fields[1].most, (NSInteger)(VZVirtualMachineConfiguration.maximumAllowedMemorySize >> 30));
    return fields[field].most;
}

NSString *saveEngineSettings(int argc, char **argv) {
    NSMutableDictionary *values = [saved() mutableCopy];
    if (argc < 2 || argc % 2) return @"Expected --cpus, --memory, --swap or --disk, each with a number.";
    for (int i = 0; i < argc; i += 2) {
        int field = 0;
        while (field < fieldCount && strcmp(argv[i], fields[field].option)) ++field;
        if (field == fieldCount) return [NSString stringWithFormat:@"Unknown setting %s.", argv[i]];
        char *end;
        long amount = strtol(argv[i + 1], &end, 10);
        NSInteger most = allowed(field);
        if (end == argv[i + 1] || *end || amount < fields[field].least || amount > most)
            return [NSString stringWithFormat:@"%s takes a whole number from %ld to %ld%@.", fields[field].option,
                    (long)fields[field].least, (long)most, field ? @" (GiB)" : @""];
        values[fields[field].name] = @(amount);
    }
    // A smaller disk would cut off data, so it can only grow.
    struct stat disk;
    NSInteger size = [values[@"diskGiB"] integerValue];
    if (size && !lstat("images.ext4", &disk) && ((off_t)size << 30) < disk.st_size)
        return [NSString stringWithFormat:@"The disk already has %lld GiB and can only grow.", disk.st_size >> 30];
    NSData *data = [NSJSONSerialization dataWithJSONObject:values options:NSJSONWritingSortedKeys error:nil];
    return [data writeToFile:file options:NSDataWritingAtomic error:nil] ? nil : @"Cannot save the settings.";
}
