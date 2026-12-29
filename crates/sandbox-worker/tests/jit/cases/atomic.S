// 排他、順序付き、LSE の命令
// go-linux の insns.S から移した (MIT、LICENSE-go-linux)。

	// ---- exclusive loads and stores of one register, and CLREX ----
	// A store-exclusive may fail with nothing in the way (an interrupt
	// between it and its load closes the monitor, in kwemu as in
	// translated code, at times that differ): those that pass retry, up
	// to RETRY times (x28 counts), from the same state.
	.equ	RETRY, 1000
	adr	x0, data
	add	x0, x0, #256
	movz	x1, #0x1122
	add	x6, x0, #8
	mov	x28, #RETRY
1:	str	x1, [x0]
	ldaxr	x2, [x0]
	add	x2, x2, #1
	stlxr	w3, x2, [x0]		// passes: w3 = 0
	cbz	w3, 2f
	subs	x28, x28, #1
	b.ne	1b
2:	ldxr	w4, [x0]
	stxr	w5, w1, [x6]		// another address: fails
	stxr	w7, w1, [x0]		// the monitor closed by the failure: fails
	ldxrh	w8, [x0]
	stxrb	w9, w8, [x0]		// another size: fails
	ldxrb	w10, [x0]
	clrex
	stxrb	w11, w10, [x0]		// closed by CLREX: fails
	mov	x28, #RETRY
1:	ldxr	x12, [x0]
	stxr	w13, xzr, [x0]		// passes: stores 0
	cbz	w13, 2f
	subs	x28, x28, #1
	b.ne	1b
2:	ldr	x14, [x0]
	mov	x28, #RETRY
1:	ldaxrh	w15, [x6]
	stlxrh	w16, w1, [x6]		// passes
	cbz	w16, 2f
	subs	x28, x28, #1
	b.ne	1b
2:	ldr	x17, [x6]
	mov	x28, #RETRY
1:	mov	x20, x0
	ldxr	x20, [x20]		// Rt = Rn: the monitor keeps the address
	stxr	w21, x1, [x0]		// passes
	cbz	w21, 2f
	subs	x28, x28, #1
	b.ne	1b
2:	mov	x28, #0
	CHECK	"exclusive"

	// ---- ordered loads and stores (LDAR, STLR), every size ----
	adr	x0, data
	add	x0, x0, #256
	movz	x1, #0x99aa
	movk	x1, #0xbbcc, lsl #16
	movk	x1, #0xddee, lsl #32
	movk	x1, #0xff11, lsl #48
	stlr	x1, [x0]
	ldar	x2, [x0]
	ldar	w3, [x0]
	ldarh	w4, [x0]
	ldarb	w5, [x0]
	add	x6, x0, #8
	stlr	w1, [x6]
	stlrh	w1, [x6, #0]
	add	x7, x6, #3
	stlrb	w1, [x7]		// a byte: any address
	ldarb	w8, [x7]
	ldar	x9, [x6]
	mov	x10, sp
	sub	sp, sp, #16
	stlr	x1, [sp]		// sp as the base
	ldar	x11, [sp]
	mov	sp, x10
	mov	x28, #RETRY
1:	ldxr	x12, [x0]		// an ordered store leaves the monitor open
	stlr	xzr, [x6]
	stxr	w13, x1, [x0]		// passes
	cbz	w13, 2f
	subs	x28, x28, #1
	b.ne	1b
2:	ldar	x14, [x6]
	mov	x28, #RETRY
1:	ldxr	x19, [x0]		// a plain store to the same place does too
	str	x6, [x0]
	stxr	w20, x1, [x0]		// passes
	cbz	w20, 2f
	subs	x28, x28, #1
	b.ne	1b
2:	ldr	x21, [x0]
	// LDAPR, which kwemu runs as LDAR (of every size; no feature)
	.inst	0xf8bfc00f		// ldapr x15, [x0]
	.inst	0xb8bfc010		// ldapr w16, [x0]
	.inst	0x78bfc0d1		// ldaprh w17, [x6]
	.inst	0x38bfc0f2		// ldaprb w18, [x7]
	mov	x28, #0
	CHECK	"ordered"

	// pairs, and mixed sizes
	adr	x0, data
	add	x0, x0, #512
	movz	x1, #0x3344
	movk	x1, #0x5566, lsl #48
	mov	x28, #RETRY
1:	stp	x1, x1, [x0]
	ldxp	x2, x3, [x0]
	add	x2, x2, #1
	stxp	w4, x3, x2, [x0]	// passes
	cbz	w4, 2f
	subs	x28, x28, #1
	b.ne	1b
2:	mov	x28, #RETRY
1:	ldaxp	w5, w6, [x0]
	stlxp	w7, w6, w5, [x0]	// passes: one word
	cbz	w7, 2f
	subs	x28, x28, #1
	b.ne	1b
2:	mov	x28, #RETRY
1:	ldxr	x8, [x0]
	stxp	w9, w1, w8, [x0]	// the same 8 bytes: passes
	cbz	w9, 2f
	subs	x28, x28, #1
	b.ne	1b
2:	mov	x28, #RETRY
1:	ldxp	w10, w11, [x0]
	stxr	w12, x1, [x0]		// the same 8 bytes: passes
	cbz	w12, 2f
	subs	x28, x28, #1
	b.ne	1b
2:	ldxp	x13, x14, [x0]
	stxp	w15, w1, w1, [x0, #0]	// 8 of the 16 bytes: this kwemu (ABI 7) fails it
	ldxr	w16, [x0]
	stxp	w17, w1, w1, [x0]	// another size: fails
	ldxp	x19, x19, [x0]		// Rt = Rt2: Rt2 wins
	ldp	x20, x21, [x0]
	ldr	x22, [x0, #8]
	mov	x28, #0
	CHECK	"exclusive-pair"
	mov	x6, sp
	sub	sp, sp, #32
	stp	x1, x1, [sp]
	mov	x28, #RETRY
1:	ldxr	x1, [sp]
	add	x1, x1, #2
	stxr	w2, x1, [sp]
	cbz	w2, 2f
	subs	x28, x28, #1
	b.ne	1b
2:	mov	x28, #RETRY
1:	ldaxp	x3, x4, [sp]
	stlxp	w5, x4, x3, [sp]
	cbz	w5, 2f
	subs	x28, x28, #1
	b.ne	1b
2:	ldp	x7, x8, [sp]
	mov	sp, x6
	mov	x28, #0
	CHECK	"exclusive-sp"

	// ---- LSE atomics: translated on a host with LSE ----
	.arch_extension lse
	adr	x0, data
	add	x0, x0, #1024
	movz	x1, #0x1234
	movk	x1, #0x8000, lsl #48
	str	x1, [x0]
	str	x1, [x0, #8]
	mov	x2, #5
	ldadd	x2, x3, [x0]		// x3 = the old value
	ldaddal	x2, x4, [x0]
	ldclr	x2, x5, [x0]
	ldeor	x1, x6, [x0]
	ldset	x2, x7, [x0]
	mov	x8, #-1
	ldsmax	x8, x9, [x0]
	ldsmin	x8, x10, [x0]
	ldumax	x2, x11, [x0]
	ldumin	x8, x12, [x0]
	swpl	x1, x13, [x0]
	stadd	x2, [x0]		// Rt = XZR
	CHECK	"lse"
	add	x6, x0, #8
	ldaddb	w2, w14, [x6]
	ldaddh	w8, w15, [x6]
	ldsmaxh	w2, w16, [x6]
	lduminb	w8, w17, [x6]
	ldeoral	w1, w19, [x6]
	CHECK	"lse-narrow"
	mov	x24, #7
	ldadd	x24, x25, [x0]		// registers that live in the state
	swp	x26, x26, [x0]		// Rs = Rt
	ldr	x27, [x0]
	cas	x27, x24, [x0]		// passes: [x0] = 7, x27 = the old value
	cas	x3, x20, [x0]		// fails: x3 = 7
	ldr	x21, [x0]
	casb	w21, w2, [x6]		// another byte: fails
	ldrb	w22, [x6]
	casalh	w22, w8, [x6]		// passes
	ldr	x23, [x6]
	mov	x10, sp
	sub	sp, sp, #16
	str	x1, [sp]
	ldadd	x2, x9, [sp]		// sp as the base
	ldr	x11, [sp]
	mov	sp, x10
	ldar	x12, [x0]
	ldarb	w13, [x6]
	mov	x28, #RETRY
1:	str	x12, [x0]
	// An atomic store of the same value leaves the monitor open. (One
	// that changes it is IMPLEMENTATION DEFINED: kwemu's store-exclusive
	// compares what its load-exclusive read, translated code's only the
	// address, and both are the architecture's.)
	ldxr	x14, [x0]
	stadd	xzr, [x0]
	stxr	w15, x1, [x0]		// passes
	cbz	w15, 2f
	subs	x28, x28, #1
	b.ne	1b
2:	ldr	x16, [x0]
	mov	x28, #0
	CHECK	"cas"

	// ---- CASP: X and W pairs, in homes or not, x30 with XZR ----
	adr	x0, data
	add	x0, x0, #1536
	movz	x2, #0x11
	movz	x3, #0x22
	stp	x2, x3, [x0]
	stp	x2, x3, [x0, #16]
	movz	x4, #0x33
	movz	x5, #0x44
	casp	x2, x3, x4, x5, [x0]		// passes: x2, x3 = 0x11, 0x22
	mov	x20, x0				// the base as a value: as it was
	ldp	x6, x7, [x0]
	casp	x2, x3, x4, x5, [x0]		// fails: x2, x3 = 0x33, 0x44
	mov	x16, x4
	mov	x17, x5
	movz	x24, #0x55
	movz	x25, #0x66
	caspal	x16, x17, x24, x25, [x0]	// passes, of registers in the state
	ldp	x8, x9, [x0]
	add	x10, x0, #16
	movz	w12, #0x77
	movz	w13, #0x88
	movz	x14, #0x11
	movk	x14, #0xffff, lsl #48		// bits a W compare ignores
	movz	x15, #0x8000, lsl #32		// low word 0: the 0x11 doubleword's upper half
	caspa	w14, w15, w12, w13, [x10]	// passes: the low two words
	ldr	x11, [x10]
	mov	x30, #0x55
	casp	x30, xzr, x2, x3, [x0]		// fails (0x66 is no 0): x30 = 0x55
	mov	x19, x30
	mov	x21, sp
	sub	sp, sp, #16
	stp	x6, x7, [sp]
	caspl	x6, x7, x4, x5, [sp]		// sp as the base: passes
	ldp	x22, x23, [sp]
	mov	sp, x21
	mov	x28, #0
	CHECK	"casp"
