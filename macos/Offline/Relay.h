// Private Unix sockets on the Mac and full-duplex relays into the Linux VM.
#import <Foundation/Foundation.h>
#include <sys/un.h>

// Bind a socket that only the current user can open, in the current folder.
// A leftover socket is replaced. Any other existing file is an error.
int listenPrivately(const char *name);
BOOL sameUser(int fd);
struct sockaddr_un privateAddress(const char *name);

// Join two stream sockets until both directions have ended. Each direction
// closes on its own, as Docker clients end standard input before reading the
// output. Returns when done. The caller still owns both descriptors.
void joinStreams(int left, int right);
