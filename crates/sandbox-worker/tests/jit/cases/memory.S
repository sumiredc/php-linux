// 読み書き。大きさ、アドレスの作り方、ページの境界、DC ZVA
// go-linux の insns.S から移した (MIT、LICENSE-go-linux)。

	// ---- loads and stores ----
	adr	x24, data
	mov	x19, x24
	str	x8, [x24]
	str	w9, [x24, #8]
	strh	w12, [x24, #12]
	strb	w11, [x24, #14]
	stur	x15, [x24, #17]
	ldr	x0, [x24]
	ldr	w1, [x24, #8]
	ldrh	w2, [x24, #12]
	ldrb	w3, [x24, #14]
	ldrsb	x4, [x24, #14]
	ldrsh	w5, [x24, #12]
	ldrsw	x6, [x19, #4]
	ldur	x7, [x24, #17]
	ldur	x16, [x24, #1]
	str	x27, [x24, #32]!
	ldr	x25, [x24], #-16
	str	x26, [x19, x10, lsl #3]
	ldr	x17, [x19, w10, uxtw #3]
	mov	x18, #-8
	ldr	x18, [x19, x18, sxtx]
	ldr	w28, [x19, w13, sxtw]
	CHECK	"offset"
	stp	x16, x17, [x24, #64]
	ldp	x26, x27, [x24, #64]
	stp	w5, w6, [x24, #-8]!
	ldpsw	x16, x17, [x24], #24
	ldp	w18, w28, [x19]
	ldr	x20, lit
	ldr	w21, lit
	ldrsw	x22, lit
	prfm	pldl1keep, [x19]
	// sp as base, pre/post index
	sub	sp, sp, #64
	stp	x0, x1, [sp, #16]
	str	x2, [sp, #-16]!
	ldp	x23, x3, [sp, #32]
	ldr	x4, [sp], #16
	add	sp, sp, #64
	CHECK	"pair-sp"
	// SIMD and FP loads and stores, DUP, MOVI
	dup	v0.2d, x8
	dup	v1.4s, w9
	dup	v2.16b, w11
	movi	v3.2d, #0xff00ff00ff00ff00
	movi	v4.4s, #0x7f, lsl #8
	mvni	v5.8h, #0x12
	str	q0, [x19, #128]
	str	q1, [x19, #144]
	stur	q2, [x19, #161]
	str	d3, [x19, #192]
	str	s4, [x19, #200]
	stp	q1, q2, [x19, #224]
	ldr	q6, [x19, #128]
	ldur	q7, [x19, #161]
	ldr	d8, [x19, #192]
	ldr	s9, [x19, #200]
	ldp	q10, q11, [x19, #224]
	ldp	d12, d13, [x19, #128]
	ldr	q14, [x19, x14]
	ldr	q15, litq
	ldr	d16, lit
	stp	q5, q4, [x24, #32]!
	ldp	s17, s18, [x24], #-8
	CHECK	"vector"
	// DC ZVA zeroes 64 bytes
	add	x0, x19, #320
	dc	zva, x0
	ldp	x1, x2, [x19, #320]
	ldp	x3, x4, [x19, #376]
	mov	x9, #-1				// an address inside the 64 bytes: rounded down
	stp	x9, x9, [x19, #256]
	stp	x9, x9, [x19, #272]
	stp	x9, x9, [x19, #288]
	stp	x9, x9, [x19, #304]
	add	x0, x19, #296
	dc	zva, x0
	ldp	x10, x11, [x19, #256]
	ldp	x12, x13, [x19, #288]
	// An access across a page boundary (kwemu does it)
	adr	x5, page2
	str	x8, [x5, #-4]
	ldr	x6, [x5, #-4]
	ldr	w7, [x5, #-2]
	// Flags live across loads and stores
	cmp	x8, x8
	ldr	x9, [x19]
	str	x9, [x19, #8]
	cset	x14, eq
	CHECK	"zva-page"

	// ---- SIMD&FP loads and stores of every size and mode ----
	adr	x0, data
	add	x0, x0, #1536
	movi	v0.16b, #0xff
	movz	x1, #0xcdef
	movk	x1, #0x89ab, lsl #16
	movk	x1, #0x4567, lsl #32
	movk	x1, #0x0123, lsl #48
	movz	x2, #0x1100
	movk	x2, #0x3322, lsl #16
	movk	x2, #0x5544, lsl #32
	movk	x2, #0x7766, lsl #48
	stp	x1, x2, [x0]
	stp	x2, x1, [x0, #16]
	ldr	q1, [x0]
	ldr	d2, [x0, #8]
	ldr	s3, [x0, #4]
	ldr	h4, [x0, #2]
	ldr	b5, [x0, #3]
	mov	v6.16b, v0.16b
	ldur	d6, [x0, #3]			// the upper half of v6 cleared
	mov	x3, #2
	ldr	s7, [x0, x3, lsl #2]
	lsl	x11, x3, #3
	ldr	q8, [x0, x11]			// 16 bytes at 16
	ldp	q9, q10, [x0]
	ldp	d11, d12, [x0, #8]
	ldp	s13, s14, [x0, #4]
	mov	x4, x0
	ldr	q15, [x4, #16]!
	ldr	d16, [x4], #-8
	ldr	q17, litq
	str	q1, [x0, #64]
	str	d2, [x0, #80]
	str	s3, [x0, #88]
	str	h4, [x0, #92]
	str	b5, [x0, #94]
	stp	q9, q10, [x0, #96]
	stp	d11, d12, [x0, #128]
	stp	s13, s14, [x0, #144]
	str	q15, [x4, #200]!
	str	d16, [x4], #8
	ldp	x5, x6, [x0, #64]
	ldp	x7, x8, [x0, #96]
	ldr	x9, [x0, #144]
	sub	x10, x4, x0
	CHECK	"modes"
	b	9f
	.balign 16
litq:	.quad	0x0123456789abcdef, 0xfedcba9876543210
lit:	.quad	0x8899aabbccddeeff
9:
