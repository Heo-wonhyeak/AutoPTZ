#include <stdint.h>
typedef struct App App;
typedef struct View View;
void operator_run(App *app);
void ptz_shutdown(App *app);
void operator_error(const char *text);
const View *ptz_view(const App *app);
void ptz_release(const View *v);
void ptz_retain(const View *v);
char *ptz_json(const View *v);
const unsigned char *ptz_pixels(const View *v, uint32_t *w, uint32_t *h);
char *ptz_action(const App *app, const View *view, const char *name,
                 const char *value, double x, double y, double gesture_age);
char *ptz_devices(const App *app);
char *ptz_authenticate(const App *app, const char *mac, const char *fingerprint,
                       const char *user, const char *password);
void ptz_free(char *s);
