// 動かしたコードの書き換え、貼り替え、権限の変更と、fork した先での書き換え

	.equ	MMAP, 222
	.equ	MUNMAP, 215
	.equ	MPROTECT, 226

.macro CALL number
	mov	x8, #\number
	svc	#0
.endm
// state の 1 つ目の番地 (実行できる方) から始まるコードを呼び、結果を reg に入れる
.macro ENTER reg
	ldr	x9, [x19, #8]
	blr	x9
	mov	\reg, x0
.endm
// 2 番目の命令を変える
.macro CHANGE place, offset
	ldr	x9, [x19, #\place]
	movz	w1, #0x1400, lsl #16
	movk	w1, #\offset
	str	w1, [x9, #4]
.endm

	adr	x19, state
	ldr	w0, [x19]
	cbnz	w0, 1f
	// 最初の周だけ。2 ページのファイルを 2 か所に写す
	adr	x0, name
	mov	x1, #0
	CALL	279			// memfd_create
	mov	x20, x0
	str	x20, [x19, #40]
	mov	x1, #8192
	CALL	46			// ftruncate
	mov	x0, #0
	mov	x1, #8192
	mov	x2, #7			// 読み書きと実行
	mov	x3, #1			// 共有
	mov	x4, x20
	mov	x5, #0
	CALL	MMAP
	str	x0, [x19, #8]
	mov	x0, #0
	mov	x1, #8192
	mov	x2, #3
	mov	x3, #1
	mov	x4, x20
	mov	x5, #0
	CALL	MMAP
	str	x0, [x19, #16]
	adr	x1, action
	adr	x0, handler
	str	x0, [x1]
	movz	x0, #0x4000, lsl #16	// SA_NODEFER | SA_SIGINFO
	movk	x0, #4
	str	x0, [x1, #8]
	mov	x0, #11			// SIGSEGV
	mov	x2, #0
	mov	x3, #8
	CALL	134			// rt_sigaction
	mov	w0, #1
	str	w0, [x19]
1:	mov	x0, sp
	str	x0, [x19, #24]

	// 2 つのページに、違う値を返すコードを置く
	ldr	x9, [x19, #16]
	adr	x10, first
	ldp	x0, x1, [x10]
	ldp	x2, x3, [x10, #16]
	stp	x0, x1, [x9]
	stp	x2, x3, [x9, #16]
	add	x9, x9, #4096
	adr	x10, second
	ldp	x0, x1, [x10]
	ldp	x2, x3, [x10, #16]
	stp	x0, x1, [x9]
	stp	x2, x3, [x9, #16]
	ldr	x9, [x19, #8]
	ic	ivau, x9
	isb

	ENTER	x20			// 1
	CHANGE	8, 3			// 同じ番地から書き、IC IVAU をしない
	ENTER	x21			// 2
	CHANGE	16, 1			// 別名から書き、IC IVAU をしない
	ENTER	x22			// 1
	CHANGE	16, 3
	ldr	x9, [x19, #8]
	dc	cvau, x9
	dsb	ish
	ic	ivau, x9
	dsb	ish
	isb
	ENTER	x23			// 2

	// 同じ番地に、別のページを貼る
	ldr	x0, [x19, #8]
	mov	x1, #4096
	mov	x2, #7
	mov	x3, #0x11		// 共有、番地を指定
	ldr	x4, [x19, #40]
	mov	x5, #4096
	CALL	MMAP
	ENTER	x24			// 3

	// 外すと、フォールトの番地が返る
	ldr	x0, [x19, #8]
	mov	x1, #4096
	CALL	MUNMAP
	adr	x0, 2f
	str	x0, [x19, #32]
	ENTER	x25
2:	mov	x25, x0
	ldr	x0, [x19, #8]
	mov	x1, #4096
	mov	x2, #7
	mov	x3, #0x11
	ldr	x4, [x19, #40]
	mov	x5, #0
	CALL	MMAP
	ENTER	x26			// 2

	// 実行の権限を外して、戻す
	ldr	x0, [x19, #8]
	mov	x1, #4096
	mov	x2, #1
	CALL	MPROTECT
	adr	x0, 3f
	str	x0, [x19, #32]
	ENTER	x27
3:	mov	x27, x0
	ldr	x0, [x19, #8]
	mov	x1, #4096
	mov	x2, #7
	CALL	MPROTECT
	ENTER	x28			// 2

	// fork した子が、同じ番地の自分の写しだけを書き換える
	adr	x9, private
	blr	x9
	mov	x10, x0
	mov	x0, #17			// SIGCHLD
	mov	x1, #0
	mov	x2, #0
	mov	x3, #0
	mov	x4, #0
	CALL	220			// clone
	cbnz	x0, 4f
	adr	x9, private
	movz	w1, #0x1400, lsl #16
	movk	w1, #3
	str	w1, [x9, #4]
	blr	x9
	CALL	93			// exit
4:	adr	x1, status
	mov	x2, #0
	mov	x3, #0
	CALL	260			// wait4
	ldr	w11, [x1]
	adr	x9, private
	blr	x9
	mov	x12, x0

	mov	x0, #0
	mov	x9, #0
	mov	x19, #0
	CHECK	"rewrite"
	b	9f

handler:
	adr	x19, state
	ldr	x0, [x1, #16]		// si_addr
	ldr	x2, [x19, #8]
	sub	x0, x0, x2
	ldr	x2, [x19, #24]
	mov	sp, x2
	ldr	x2, [x19, #32]
	br	x2

	.balign	8
first:	nop
	b	1f
1:	movz	x0, #1
	ret
	movz	x0, #2
	ret
	nop
	nop
second:	nop
	b	1f
1:	movz	x0, #3
	ret
	.zero	16
name:	.asciz	"code"

	.pushsection .private, "awx"
	.balign	4096
private:
	nop
	b	1f
1:	movz	x0, #4
	ret
	movz	x0, #5
	ret
	.popsection
	.pushsection .bss
	.balign	8
state:	.zero	48	// 用意が済んだか、コードの 2 つの番地、sp、フォールトの後に進む所、ファイル
action:	.zero	32
status:	.zero	8
	.popsection
	.balign	4
9:
