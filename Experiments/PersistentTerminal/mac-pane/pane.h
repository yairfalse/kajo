// Private to the opt-in Mac build. The same worker must open, step and
// close exactly once. Strings are borrowed NUL-terminated UTF-8 JSON.
// A null action waits for output or a readable wake descriptor. A null
// result means no frame. A non-null result lasts until the next call.
typedef struct KajoPane KajoPane;
// While true, step with a null action to drain the current input first.
_Bool kajo_pane_pending(const KajoPane * _Nonnull pane);
KajoPane * _Nonnull kajo_pane_open(const char * _Nonnull launch);
const char * _Nullable kajo_pane_step(KajoPane * _Nonnull pane, int wake, const char * _Nullable action);
void kajo_pane_close(KajoPane * _Nonnull pane);
