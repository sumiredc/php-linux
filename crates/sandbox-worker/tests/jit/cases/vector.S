// ベクトルの移動、即値、論理演算、内積
// go-linux の insns.S から移した (MIT、LICENSE-go-linux)。

	// ---- SDOT, UDOT (DOTPROD): bytes at their edges, accumulators at
	// the wrap, vector and by element (Vm past v15) ----
	.arch_extension dotprod
	adr	x0, data
	add	x0, x0, #2048
	movi	v0.16b, #0x80
	movi	v1.16b, #0xff
	movz	x1, #0x7f81
	movk	x1, #0x01fe, lsl #16
	movk	x1, #0x80ff, lsl #32
	movk	x1, #0x407f, lsl #48
	fmov	d2, x1
	fmov	v2.d[1], x1
	movz	x2, #0xffff, lsl #16		// 0xffff0000
	movz	x3, #0x8000, lsl #16		// 0x80000000
	mov	x4, #0x7fffffff
	mov	x5, #-1
	stp	w4, w5, [x0]
	stp	w3, w2, [x0, #8]
	ldr	q3, [x0]			// the accumulators
	mov	v20.16b, v3.16b
	sdot	v20.4s, v0.16b, v0.16b
	mov	v21.16b, v3.16b
	udot	v21.2s, v1.8b, v1.8b		// the upper half cleared
	mov	v22.16b, v3.16b
	sdot	v22.4s, v2.16b, v1.16b
	mov	v23.16b, v3.16b
	udot	v23.4s, v2.16b, v0.16b
	mov	v31.16b, v2.16b
	mov	v24.16b, v3.16b
	sdot	v24.4s, v1.16b, v31.4b[3]
	mov	v25.16b, v3.16b
	udot	v25.2s, v2.8b, v31.4b[1]
	mov	v17.16b, v0.16b
	mov	v26.16b, v3.16b
	sdot	v26.4s, v2.16b, v17.4b[0]
	mov	v27.16b, v3.16b
	udot	v27.4s, v27.16b, v2.4b[2]	// Vd as an operand
	CHECK	"dot"

	// ---- SIMD&FP moves, immediates, logic and selects ----
	movz	x1, #0xbff8, lsl #48		// -1.5
	movz	x2, #0x1234
	movk	x2, #0x8765, lsl #16
	fmov	d0, x1
	fneg	d1, d0
	fabs	d2, d0
	fmov	s3, w2
	fneg	s4, s3
	fabs	s5, s3
	fmov	d6, d0
	dup	v7.16b, w2
	dup	v8.8h, w2
	dup	v9.4s, w2
	dup	v10.2d, x1
	dup	v11.8b, w2
	movi	v12.4s, #0xab, lsl #8
	movi	v13.8h, #0xcd, lsl #8
	movi	v14.2d, #0xff00ff0000ff00ff
	movi	v15.4s, #0x12, msl #16
	mvni	v29.4s, #0x9a, msl #8
	mvni	v16.4s, #0x34, lsl #24
	mvni	v17.4h, #0x56
	mov	v18.16b, v7.16b
	orr	v18.4s, #0x80, lsl #16
	mov	v19.16b, v7.16b
	bic	v19.8h, #0x12
	fmov	v20.4s, #-0.5
	fmov	v21.2d, #3.0
	movi	d22, #0xff00ff00ff00ff00
	mov	v23.16b, v14.16b
	fmov	v23.d[1], x1
	fmov	x24, v10.d[1]
	cmp	x2, #0
	fcsel	d25, d0, d1, lt
	fcsel	s26, s3, s4, ge
	eor	v27.8b, v7.8b, v14.8b
	orn	v28.16b, v8.16b, v13.16b
	CHECK	"moves"
