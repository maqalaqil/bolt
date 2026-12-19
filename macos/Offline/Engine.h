// Start, stop and describe the Linux engine without the desktop app.
#import <Foundation/Foundation.h>

// BoltGuest engine start|stop|restart|status [--json] DIRECTORY
// BoltGuest engine set --cpus|--memory|--swap|--disk NUMBER... DIRECTORY
int engineCommand(int argc, char **argv);

// Serve one command on the engine socket. Returns YES when it asks to stop.
BOOL answerEngineCommand(int client, NSDictionary *status);

// Ask the engine of the current folder. nil means that none is running.
NSDictionary *askEngine(const char *command);
BOOL serving(NSDictionary *status);
