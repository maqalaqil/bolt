// Publish container ports on the Mac for as long as the guest claims them.
#import <Foundation/Foundation.h>

// Serve one claim from the guest on this thread. The guest sends
// "tcp ADDRESS PORT\n" and gets "ok\n" or a reason. The Mac port stays open
// until the guest closes the claim. Each client is passed to `connect`, which
// takes ownership of the descriptor.
void servePortClaim(int claim, void (^connect)(int client, uint16_t port));
