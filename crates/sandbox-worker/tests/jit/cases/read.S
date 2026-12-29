// 動かしたページに、カーネルが read(2) でコードを書く。IC IVAU もフラッシュもない

.macro CALL number
	mov	x8, #\number
	svc	#0
.endm

	mov	x0, #0
	mov	x1, #4096
	mov	x2, #7			// 読み書きと実行
	mov	x3, #0x22		// 非共有、無名
	mov	x4, #-1
	mov	x5, #0
	CALL	222			// mmap
	mov	x19, x0
	adr	x0, pipe
	mov	x1, #0
	CALL	59			// pipe2
	adr	x9, code
	ldp	x10, x11, [x9]
	str	x10, [x19]
	str	x11, [x19, #2048]
	ic	ivau, x19
	add	x12, x19, #2048
	ic	ivau, x12
	dsb	ish
	isb
	blr	x19			// 1。同じページの、別の所を動かす
	mov	x22, x0

	// 動いたことのない所に読み込んで、呼ぶ
	adr	x21, pipe
	ldr	w0, [x21, #4]
	adr	x1, loaded
	mov	x2, #20
	CALL	64			// write
	ldr	w0, [x21]
	add	x1, x19, #2048
	mov	x2, #20
	CALL	63			// read
	mov	x23, x0
	mov	x9, x19
	add	x12, x19, #2048
	blr	x12			// 3。前の内容の 2 ではない
	mov	x24, x0
	blr	x19			// 5。読み込んだコードが、動かした所を書き換えた
	mov	x25, x0

	ldr	w0, [x21]
	CALL	57			// close
	ldr	w0, [x21, #4]
	CALL	57
	mov	x0, x19
	mov	x1, #4096
	CALL	215			// munmap
	mov	x9, #0
	mov	x12, #0
	mov	x19, #0
	mov	x21, #0
	CHECK	"read"
	b	9f

	.balign	16
code:	mov	x0, #1
	ret
	mov	x0, #2
	ret
loaded:	ldr	w10, 1f
	str	w10, [x9]
	mov	x0, #3
	ret
1:	mov	x0, #5
	.pushsection .bss
	.balign	8
pipe:	.zero	8
	.popsection
9:
