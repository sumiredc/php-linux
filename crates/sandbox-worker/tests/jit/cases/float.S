// 浮動小数点と、NaN や丸めの扱い、FJCVTZS
// go-linux の insns.S から移した (MIT、LICENSE-go-linux)。

// FPOPS runs floating-point operations under FPCR = x20 and dumps the
// registers: results in d/s and x registers, FPSR's flags in x17.
.macro FPOPS name
	msr	fpcr, x20
	msr	fpsr, xzr
	movz	x0, #0x3ff0, lsl #48		// 1.0
	movz	x1, #0x4008, lsl #48		// 3.0
	movz	x2, #0x7ff4, lsl #48		// a signalling NaN
	movz	x3, #0x7ff8, lsl #48
	movk	x3, #0x0123			// a quiet NaN with a payload
	mov	x4, #1				// the smallest subnormal
	mov	x5, #0x7fefffffffffffff		// the largest double
	movz	x6, #0xbff8, lsl #48		// -1.5
	movz	x7, #0x3fe0, lsl #48		// 0.5
	movz	w8, #0x3fc0, lsl #16		// 1.5f
	movz	w9, #0x7f80, lsl #16
	movk	w9, #0x0001			// a signalling NaN (single)
	fmov	d0, x0
	fmov	d1, x1
	fmov	d2, x2
	fmov	d3, x3
	fmov	d4, x4
	fmov	d5, x5
	fmov	d6, x6
	fmov	d7, x7
	fmov	s8, w8
	fmov	s9, w9
	fdiv	d16, d0, d1			// inexact
	fadd	d17, d5, d5			// overflow
	fmul	d18, d4, d7			// underflow
	fdiv	d19, d0, d10			// d10 = 0: divide by zero after fmov below
	fmov	d10, xzr
	fdiv	d19, d0, d10
	fsub	d20, d2, d1			// invalid: a signalling NaN
	fadd	d21, d3, d1			// a quiet NaN propagates
	fmax	d22, d3, d1
	fmaxnm	d23, d3, d1
	fmin	d24, d6, d0
	fminnm	d25, d6, d3
	fnmul	d26, d6, d1
	fmadd	d27, d0, d1, d6
	fmsub	d28, d6, d6, d4
	fnmadd	d29, d7, d1, d0
	fnmsub	d30, d16, d1, d0
	fsqrt	d31, d1
	fabs	d11, d6
	fneg	d12, d0
	fcvt	s13, d16
	fcvt	d14, s8
	fadd	s15, s8, s9			// single, signalling NaN
	frintn	d0, d6
	frintp	d1, d6
	frintm	d2, d6
	frintz	d3, d6
	frinta	d4, d6
	frintx	d5, d16
	frinti	d7, d16
	fcvtzs	x21, d6
	fcvtzu	x22, d6
	fcvtns	x23, d27
	fcvtps	w24, d16
	fcvtms	x25, d6
	fcvtas	x26, d6
	fcvtau	w27, d16
	fcvtzs	w28, d17			// out of range: saturates, invalid
	scvtf	d8, x6
	ucvtf	s9, w6
	fmov	x10, d16
	fmov	w11, s8
	fmov	x12, v16.d[1]
	fmov	v20.d[1], x0
	fcmp	d16, d0
	mrs	x2, nzcv
	cset	x13, mi
	fcmpe	d21, d0				// invalid: a NaN
	mrs	x3, nzcv
	cset	x14, vs
	fcmp	d6, #0.0
	mrs	x4, nzcv
	cset	x15, lt
	fccmp	d0, d1, #0x4, ne
	cset	x16, eq
	fcsel	d6, d0, d1, ge
	fmov	d10, #-2.5
	CHECK	"\name"
	and	v0.16b, v16.16b, v17.16b
	orr	v1.16b, v16.16b, v17.16b
	eor	v2.16b, v16.16b, v17.16b
	bic	v3.16b, v16.16b, v17.16b
	orn	v4.8b, v16.8b, v17.8b
	mov	v5.16b, v16.16b
	bsl	v7.16b, v16.16b, v17.16b
	bit	v8.16b, v16.16b, v17.16b
	bif	v9.16b, v16.16b, v17.16b
	mrs	x17, fpsr
	mrs	x18, fpcr
	CHECK	"\name-bit"
.endm

	// ---- scalar floating point and vector logic: the same operations
	// under four FPCR settings (default; FZ and DN; RMode RP; RMode RM),
	// with FPSR's flags read after each set ----
	mrs	x19, fpcr
	mov	x20, #0
	FPOPS	"fp-default"
	movz	x20, #0x0300, lsl #16		// FZ, DN
	FPOPS	"fp-fz-dn"
	movz	x20, #0x0040, lsl #16		// RP
	FPOPS	"fp-rp"
	movz	x20, #0x0080, lsl #16		// RM
	FPOPS	"fp-rm"
	msr	fpcr, x19
	msr	fpsr, xzr

	// ---- FJCVTZS (JSCVT): kwemu's own cases, under FPCR 0 and FZ ----
	// Each case's result in the low word of x0-x15, its NZCV (from N, C,
	// V set before) shifted to bits 32-35, its FPSR (from DZC) to 40 on.
.macro JS d, k
	ldr	d31, [x23, #8*\k]
	msr	nzcv, x26
	msr	fpsr, x27
	.inst	0x1e7e03e0 + \d		// fjcvtzs w\d, d31
	mrs	x24, nzcv
	mrs	x25, fpsr
	orr	x\d, x\d, x24, lsl #4
	orr	x\d, x\d, x25, lsl #40
.endm
.macro JSALL
	JS	0, 0
	JS	1, 1
	JS	2, 2
	JS	3, 3
	JS	4, 4
	JS	5, 5
	JS	6, 6
	JS	7, 7
	JS	8, 8
	JS	9, 9
	JS	10, 10
	JS	11, 11
	JS	12, 12
	JS	13, 13
	JS	14, 14
	JS	15, 15
.endm
	adr	x23, jsvals
	movz	x26, #0xb000, lsl #16		// N, C, V
	mov	x27, #2				// DZC
	msr	fpcr, xzr
	JSALL
	CHECK	"fjcvtzs"
	movz	x20, #0x100, lsl #16		// FZ
	msr	fpcr, x20
	JSALL
	.inst	0x1e7e03ff			// fjcvtzs wzr, d31: NZCV and FPSR only
	mrs	x16, nzcv
	mrs	x17, fpsr
	msr	fpcr, xzr
	msr	fpsr, xzr
	CHECK	"fjcvtzs-fz"
	b	9f
	.balign 16
	// FJCVTZS's operands: kwemu's own cases (src/a64/fp.zig)
jsvals:
	.quad	0x0
	.quad	0x8000000000000000
	.quad	0x41dfffffffc00000
	.quad	0xc1e0000000000000
	.quad	0xc1e0000000180000
	.quad	0x41f0000000180000
	.quad	0xc1f0000000100000
	.quad	0x43e0000000000000
	.quad	0xc3e0000000000000
	.quad	0x4530000000000000
	.quad	0x4520000000000001
	.quad	0x7fefffffffffffff
	.quad	0x7ff0000000000000
	.quad	0x7ff0000000000001
	.quad	0x7ff8000000000001
	.quad	0x1
9:
