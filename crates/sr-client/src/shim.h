// What the parts of the client's windows share.

#import <Cocoa/Cocoa.h>

// Lets [NSApp run] return.
void sr_stop_app(void);
// Menus so that Quit works and text fields accept copy and paste.
void sr_app_setup(void);
// Shown in Mission Control and Cmd+` like a document window.
void sr_list_window(NSWindow *window);
