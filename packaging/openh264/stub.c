/* Link-time stand-in for Cisco's libopenh264.so.7. Never shipped or loaded. */
long WelsCreateDecoder (void **decoder) { (void) decoder; return 1; }
void WelsDestroyDecoder (void *decoder) { (void) decoder; }
