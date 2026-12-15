// Render the Bolt mark at the ten sizes used by an Apple icon set.
#import <AppKit/AppKit.h>

static NSColor *rgb(int r, int g, int b) {
    return [NSColor colorWithSRGBRed:r/255. green:g/255. blue:b/255. alpha:1];
}

int main(int argc, char **argv) {
    if (argc != 2) return 2;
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
            NSAffineTransform *transform = NSAffineTransform.transform;
            [transform scaleBy:n/1024.];
            [transform concat];
            NSBezierPath *tile = [NSBezierPath bezierPathWithRoundedRect:NSMakeRect(90,90,844,844)
                                                              xRadius:198 yRadius:198];
            NSGradient *base = [[NSGradient alloc] initWithStartingColor:rgb(232,76,0)
                                                            endingColor:rgb(255,175,31)];
            [base drawInBezierPath:tile angle:76];
            NSBezierPath *mark = [NSBezierPath bezierPath];
            [mark moveToPoint:NSMakePoint(561,819)];
            [mark lineToPoint:NSMakePoint(264,456)];
            [mark lineToPoint:NSMakePoint(477,456)];
            [mark lineToPoint:NSMakePoint(414,199)];
            [mark lineToPoint:NSMakePoint(763,599)];
            [mark lineToPoint:NSMakePoint(548,599)];
            [mark lineToPoint:NSMakePoint(632,819)];
            [mark closePath];
            [rgb(255,255,247) setFill];
            [mark fill];
            [NSGraphicsContext restoreGraphicsState];
            NSString *file = [NSString stringWithFormat:@"%s/icon_%dx%d%@.png",
                              argv[1], size, size, scale == 2 ? @"@2x" : @""];
            if (![[rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}]
                    writeToFile:file atomically:YES]) return 1;
        }
    }
    return 0;
}
