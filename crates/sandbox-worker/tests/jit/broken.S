// 比べる仕組みが、壊れた結果を見つけることの確認用。BROKEN が 0 なら正しい結果、他なら 1 か所だけが違う。

	adr	x24, page2
	add	x5, x5, #(BROKEN == 1)
	.if	BROKEN == 8
	// 7 周目からの間違い
	adr	x16, count
	ldr	w17, [x16]
	add	w17, w17, #1
	str	w17, [x16]
	cmp	w17, #7
	cinc	x5, x5, hs
	.pushsection .bss
count:	.zero	4
	.popsection
	.else
	.rept	6
	nop
	.endr
	.endif
	cmp	xzr, xzr
	.if	BROKEN == 2
	cmp	x5, x6
	.else
	nop				// 後ろの場所を変えない
	.endif
	.if	BROKEN == 3
	mov	v31.b[15], w5
	.else
	nop
	.endif
	mov	w16, #(BROKEN == 4)
	strb	w16, [x24, #3]
	mov	x16, #0
	mov	x17, #(BROKEN == 5) << 4		// IXC
	msr	fpsr, x17
	mov	x17, #0
	CHECK	"first"
	.if	BROKEN == 6
	CHECK	"extra"
	.endif
	.if	BROKEN == 7
	udf	#0
	.endif
