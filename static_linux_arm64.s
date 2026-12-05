//go:build linux && scarf_static && arm64

#include "textflag.h"

// func cloneStartThread(flags, childSP, entryAddr, childTidPtr uintptr) int64
TEXT ·cloneStartThread(SB), NOSPLIT, $32-40
	// Block all blockable signals on the parent thread BEFORE clone so the
	// child inherits a fully masked signal set from instruction 0.
	// Local slots start at 8(RSP) because 0(RSP) holds saved LR.
	MOVD $-1, R1
	MOVD R1, 8(RSP)
	MOVD $2, R0        // SIG_SETMASK
	ADD $8, RSP, R1    // &newset
	ADD $16, RSP, R2   // &oldset
	MOVD $8, R3        // sigsetsize = 8
	MOVD $135, R8      // SYS_rt_sigprocmask
	SVC

	MOVD flags+0(FP), R0
	MOVD childSP+8(FP), R1
	MOVD entryAddr+16(FP), R9
	MOVD childTidPtr+24(FP), R4 // ctid (arm64 clone: flags, stack, ptid, tls, ctid)
	MOVD $0, R2                 // ptid = NULL
	MOVD $0, R3                 // newtls = 0
	MOVD $220, R8               // SYS_clone
	SVC
	CBZ R0, child

	// Parent: restore original signal mask and return child TID or -errno.
	MOVD R0, 24(RSP)
	MOVD $2, R0        // SIG_SETMASK
	ADD $16, RSP, R1   // &oldset
	MOVD $0, R2
	MOVD $8, R3
	MOVD $135, R8      // SYS_rt_sigprocmask
	SVC
	MOVD 24(RSP), R0
	MOVD R0, ret+32(FP)
	RET

child:
	MOVD $0, R29
	MOVD $0, R0 // AAPCS64: X0 = rtld_fini = NULL
	JMP (R9)

// func cpuPause()
TEXT ·cpuPause(SB), NOSPLIT, $0-0
	YIELD
	RET
