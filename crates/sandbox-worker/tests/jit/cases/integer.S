// 整数の演算、比較、選択、乗除算、ビット操作
// go-linux の insns.S から移した (MIT、LICENSE-go-linux)。

	// ---- integer data processing, homed and spilled registers ----
	add	x16, x17, x18
	sub	x24, x25, #0xfff
	add	x25, x24, #1, lsl #12
	adds	x26, x27, x28
	CHECK	"adds"
	subs	x27, x26, x0
	add	w28, w16, w17, lsl #3
	sub	x29, x29, #0
	add	x0, x24, x25, asr #7
	add	x1, x26, w27, sxtw #2
	add	x2, x28, w16, uxth #1
	CHECK	"subs-extend"
	adds	x3, x3, #1
	CHECK	"adds-immediate"
	adc	x4, x16, x17
	sbcs	x5, x24, x25
	and	x16, x8, #0xff00ff00ff00ff00
	orr	x17, x9, #0x8000000000000001
	eor	x18, x16, #0x7
	CHECK	"carry-logical"
	ands	x24, x8, #0x6
	bic	x25, x9, x16, lsl #4
	orn	x26, x24, x25, ror #3
	eon	w27, w16, w17
	CHECK	"logical-shift"
	ubfx	x6, x8, #3, #17
	sbfx	x7, x25, #40, #20
	bfi	x16, x9, #12, #8
	bfxil	x17, x24, #5, #11
	lsl	x18, x24, #13
	lsr	w24, w25, #9
	asr	x25, x26, #63
	extr	x26, x16, x17, #23
	ror	w27, w18, #5
	movk	x28, #0xbeef, lsl #32
	CHECK	"bitfield"
	cmp	x16, x17
	csel	x0, x16, x17, lt
	csinc	x1, x24, x25, ge
	csinv	x2, x26, x27, eq
	csneg	x3, x28, x18, ne
	cset	x4, hi
	CHECK	"select"
	ccmp	x24, #5, #4, ne
	cset	x5, eq
	CHECK	"ccmp"
	ccmn	x25, x26, #2, ge
	cset	x6, cs
	CHECK	"ccmn"
	mul	x16, x17, x18
	madd	x24, x25, x26, x27
	msub	x7, x16, x24, x28
	smull	x25, w26, w27
	umulh	x26, x8, x9
	smulh	x27, x15, x1
	umaddl	x28, w8, w9, x16
	CHECK	"multiply"
	udiv	x16, x17, x10
	sdiv	x17, x15, x6
	sdiv	x18, x24, xzr
	udiv	w24, w25, w13
	lslv	x25, x26, x5
	lsrv	w26, w27, w14
	asrv	x27, x15, x10
	rorv	x28, x8, x24
	CHECK	"divide-shift"
	rbit	x16, x17
	rev	x17, x18
	rev16	w18, w24
	rev32	x24, x25
	clz	x25, x26
	cls	w26, w27
	CHECK	"reverse-count"
	crc32b	w16, w17, w18
	crc32h	w17, w16, w24
	crc32w	w18, w17, w25
	crc32x	w24, w18, x26
	crc32cb	w25, w24, w27
	crc32ch	w26, w25, w28
	crc32cw	w27, w26, w8
	crc32cx	w28, w27, x9
	crc32x	w8, wzr, x10
	crc32cx	w9, w9, xzr
	CHECK	"crc"
