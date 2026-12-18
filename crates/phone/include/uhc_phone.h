/* In-process HiPhi DJ engine (crates/phone). Every call takes one NUL-terminated
 * UTF-8 JSON request and returns {"data":...} or {"error":"..."} as a new
 * NUL-terminated UTF-8 string. Calls block, so issue them from a worker thread.
 * Release each returned buffer exactly once with uhc_phone_free. */
#ifndef UHC_PHONE_H
#define UHC_PHONE_H

#ifdef __cplusplus
extern "C" {
#endif

char *uhc_phone_call(const char *input);
void uhc_phone_free(char *buffer);

#ifdef __cplusplus
}
#endif

#endif
