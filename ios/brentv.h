// What the Rust core (src/ios.rs) and the Swift shell call of each other.
// Places and sizes are points of the screen; texts are UTF-8.

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

// The core, called on the main thread only, and never from within a function
// it calls itself.

/// `home` is the app's own folder, `data` the one in it for what it keeps.
void br_start(const char *home, const char *data);
/// The screen has this many pixels, `scale` of them to a point. `insets` are
/// the top, right, bottom and left taken by the system; `text` is how much
/// larger than usual the person wants text.
void br_resize(int32_t width, int32_t height, float scale, float text, const float *insets,
               float keyboard);

enum { BR_MOVE, BR_DOWN, BR_UP, BR_CANCEL, BR_LEAVE, BR_SECONDARY, BR_WHEEL, BR_WHEEL_END, BR_ZOOM };
/// Finger 0 is a mouse. For a wheel, x and y say how far it moved.
void br_pointer(int32_t what, uint64_t finger, float x, float y);
/// A key by its character, or as AppKit numbers it.
void br_key(uint32_t key, const char *text, bool shift, bool control, bool alt, bool command);
/// The text field was changed to this, or confirmed (null).
void br_text(const char *text);

/// Brings the picture up to date; true when it has to be painted.
bool br_settle(void);
/// Paints into the frame of `age` frames ago, 0 for one of unknown content.
void br_paint(uint32_t *pixels, size_t stride, size_t size, size_t age);
/// Seconds until `br_tick` is due, or below zero.
double br_next(void);
void br_tick(void);
/// Results of background work arrived.
void br_news(void);

/// The app is put aside and may never come back, or is there again.
void br_active(bool on);
/// The time asked for with `ios_stay_awake` is over.
void br_expired(void);

/// A copy of the file the person chose, which the core may move away.
void br_picked(const char *path);
/// Whether the person found a place for the file.
void br_saved(bool done);

/// Where the player is, in seconds.
void br_played(double seconds);
/// It came to the end; it stays open.
void br_ended(void);
/// It is gone. `failed`: without showing anything, when it was told to be
/// quiet about that.
void br_closed(bool failed);

typedef struct {
    uint64_t id;
    float x, y, width, height, size;
    const char *text, *hint;
    bool secret;
    /// 0 for text, 1 for an address, 2 for numbers.
    int32_t keys;
} br_field;
/// The text field to show, or null. It is valid until the next call.
const br_field *br_field_shown(void);

/// Has the core keep what VoiceOver reads.
void br_listen(bool on);
/// Calls `each` with everything on the screen; `id` is 0 for plain text.
void br_elements(void *to, void (*each)(void *to, uint64_t id, float x, float y, float width,
                                        float height, const char *text));
void br_activate(uint64_t id);

// The shell, called on the main thread but for the last three and `ios_wake`.

void ios_wake(void);
void ios_copy(const char *text);
/// Null or a text for the core to free.
char *ios_paste(void);
void ios_open(const char *url);
void ios_pick(void);
/// Lets the person put this file somewhere.
void ios_save(const char *path);
/// Has the system give the app time in the background while this is on.
void ios_stay_awake(bool on);

typedef struct {
    /// An address, or the path of a file.
    const char *url;
    /// Empty for the usual one.
    const char *agent;
    const char *title;
    double start;
    /// Begins at the beginning, though more is added at the end.
    bool whole;
    bool live;
    /// Its sound goes on when the app is put aside.
    bool background;
    /// Goes on as a small picture over other apps.
    bool corner;
    /// Closes without a word if there is nothing to see.
    bool quiet;
} br_video;
/// Opens the player. False when it can't ask with that agent.
bool ios_play(const br_video *video);
void ios_stop(void);
void ios_title(const char *title);

/// Finds a font that has the character `with` unless that is 0, and writes
/// its file and PostScript name, `room` bytes each.
bool ios_font(const char *family, bool bold, bool italic, uint32_t with, char *file, char *name,
              size_t room);

typedef struct {
    const char *file, *name;
    /// The font itself when it has no file.
    const uint8_t *data;
    size_t length;
    /// No other font ever has the same.
    uint64_t key;
    /// A variable font's weight (0 for none) and optical size.
    float weight, optical;
    float size, shift;
    uint16_t id;
    bool embolden, slant;
} br_glyph;
typedef struct {
    int32_t width, height, left, top;
    bool colored;
} br_mask;
/// Draws a glyph: a byte for each pixel, or four when it has colors. The core
/// frees it. Null when there is nothing to see.
uint8_t *ios_glyph(const br_glyph *glyph, br_mask *mask);

typedef struct {
    const char *url;
    /// One to a line.
    const char *headers;
    /// Sent with PUT unless null.
    const uint8_t *body;
    size_t length;
    /// Seconds without anything new, and altogether; 0 for no limit.
    double idle, total;
    /// Its reader may be slow, and the server has to wait for it.
    bool alone;
    /// Null, or ends the request once it is true.
    const volatile bool *stop;
} br_request;
/// Sends a request and waits for its end; 0 or an NSURLError. Redirects are
/// answers like others.
int32_t ios_send(const br_request *request, void *to);
// Called by it with what arrives; false when no more is wanted.
void br_answer(void *to, int32_t status, const char *headers);
bool br_body(void *to, const uint8_t *data, size_t length);
