#pragma once

// UTF-8 JSON. Input is borrowed for the call; free the result with uhc_phone_free.
char * _Nonnull uhc_phone_call(const char * _Nonnull input);
void uhc_phone_free(char * _Nonnull buffer);
