// Publish container ports on the Mac for as long as the guest claims them.
#import <Foundation/Foundation.h>

// Serve one claim from the guest on this thread. The guest sends
// "tcp|udp ADDRESS PORT DIAL\n". ADDRESS "*" means every IPv4 and IPv6 address,
// PORT 0 lets macOS choose. The answer is "ok PORT\n", "used\n" or a reason.
// The guest ends the claim with "release\n" or EOF. The Mac closes the
// listeners before closing the claim to acknowledge port reuse.
//
// Each client is passed to `connect`, which takes ownership of the descriptor,
// sends `greeting` to the guest and then relays the stream. A UDP client is a
// stream of datagrams, each after its size in two bytes.
void servePortClaim(int claim, void (^connect)(int client, NSData *greeting));
