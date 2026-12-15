// Rasterize the same vector artwork used by the project at each Retina size.
#import <AppKit/AppKit.h>

int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc != 3) return 2;
        NSImage *icon = [[NSImage alloc] initWithContentsOfFile:@(argv[1])];
        if (!icon || !icon.isValid) return 1;
        for (int size = 16; size <= 512; size *= 2) {
            if (size == 64) continue;
            for (int scale = 1; scale <= 2; scale++) @autoreleasepool {
                int n = size * scale;
                NSBitmapImageRep *rep = [[NSBitmapImageRep alloc]
                    initWithBitmapDataPlanes:NULL pixelsWide:n pixelsHigh:n bitsPerSample:8
                    samplesPerPixel:4 hasAlpha:YES isPlanar:NO colorSpaceName:NSCalibratedRGBColorSpace
                    bytesPerRow:0 bitsPerPixel:0];
                [NSGraphicsContext saveGraphicsState];
                NSGraphicsContext.currentContext = [NSGraphicsContext graphicsContextWithBitmapImageRep:rep];
                [icon drawInRect:NSMakeRect(0, 0, n, n) fromRect:NSZeroRect
                       operation:NSCompositingOperationCopy fraction:1.0];
                [NSGraphicsContext restoreGraphicsState];
                NSString *file = [NSString stringWithFormat:@"%s/icon_%dx%d%@.png",
                                  argv[2], size, size, scale == 2 ? @"@2x" : @""];
                if (![[rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}]
                        writeToFile:file atomically:YES]) return 1;
            }
        }
    }
    return 0;
}
