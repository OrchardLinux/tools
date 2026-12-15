#include <stdint.h>
char shellcode_begin[4], shellcode_end[4];
uint32_t larm_init_tramp, flush_dcache, invalidate_icache, kern_base, kern_tramp_phys = 0x9bf00000;
