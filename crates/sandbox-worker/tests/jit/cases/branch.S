// 分岐、呼び出し、ADRP、SVC、自己書き換え
// go-linux の insns.S から移した (MIT、LICENSE-go-linux)。

	// ---- branches ----
	mov	x0, #0
	mov	x1, #100
1:	add	x0, x0, x1
	subs	x1, x1, #1
	b.ne	1b
	mov	x2, #0
	mov	x24, #37
2:	tbz	x24, #0, 3f
	add	x2, x2, #1
3:	lsr	x24, x24, #1
	cbnz	x24, 2b
	mov	x3, #0
	mov	x25, #5
4:	add	x3, x3, x25
	sub	x25, x25, #1
	cbz	x25, 5f
	b	4b
5:	CHECK	"loop"
	bl	leaf
	mov	x4, x0
	adr	x26, leaf
	blr	x26
	mov	x5, x0
	adr	x27, 6f
	br	x27
	mov	x5, #0xbad
6:	mov	x6, #0
	mov	x16, #8
7:	tbnz	x16, #3, 8f
	add	x6, x6, #1
8:	sub	x16, x16, #1
	cbnz	x16, 7b
	.inst	0x90000009              // adrp x9, . (this page)
	.inst	0xb000000a              // adrp x10, . + 4096
	.inst	0xf0fffffb              // adrp x27, . - 4096 (x27 is homeless)
	mov	x8, #174                // getuid: 0 for root, the same in both runs
	svc	#0
	mov	x7, #1
	CHECK	"call"

	// ---- self-modifying code ----
	adr	x0, smc
	ldr	w1, movz42
	str	w1, [x0]
	dc	cvau, x0
	dsb	ish
	ic	ivau, x0
	dsb	ish
	isb
	bl	smc
	mov	x2, x0
	adr	x0, smc
	ldr	w1, movz43
	str	w1, [x0]
	dc	cvau, x0
	dsb	ish
	ic	ivau, x0
	dsb	ish
	isb
	bl	smc
	mov	x3, x0
	CHECK	"self-modify"
	b	9f
leaf:
	mov	x0, #77
	ret

	.balign 4
movz42:	movz	x0, #42
movz43:	movz	x0, #43

	// 書き換えるコード
	.pushsection .smc, "awx"
	.balign 4
smc:
	movz	x0, #1
	ret
	.popsection
9:
