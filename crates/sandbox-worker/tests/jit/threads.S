// 1 つのメモリを、3 つのスレッドで数える。記録するのは、切り替わる時機によらない合計だけ。
//
// LDXR と STXR の間や、ロックを持つ間に sched_yield を呼び、他のスレッドに必ず書かせる。

	.equ	THREADS, 3
	.equ	LOOPS, 1000

	adr	x19, data
	mov	x20, #THREADS
1:	add	x21, x19, x20, lsl #6
	add	x21, x21, #512		// 終わると、カーネルが 0 にして起こす
	mov	w1, #1
	str	w1, [x21]
	// CLONE_VM、FS、FILES、SIGHAND、THREAD、SYSVSEM、CHILD_CLEARTID。スタックは使わない
	movz	x0, #0x0f00
	movk	x0, #0x25, lsl #16
	mov	x1, #0
	mov	x2, #0
	mov	x3, #0
	mov	x4, x21
	mov	x8, #220		// clone
	svc	#0
	cbz	x0, thread
	tbz	x0, #63, 2f
	udf	#0
2:	subs	x20, x20, #1
	b.ne	1b
	mov	x20, #THREADS
3:	add	x21, x19, x20, lsl #6
	add	x21, x21, #512
4:	ldar	w2, [x21]
	cbz	w2, 5f
	mov	x0, x21
	mov	x1, #0			// FUTEX_WAIT
	mov	x3, #0
	mov	x8, #98			// futex
	svc	#0
	b	4b
5:	subs	x20, x20, #1
	b.ne	3b
	ldp	x5, x6, [x19]
	ldp	x7, x8, [x19, #16]
	ldp	x9, x10, [x19, #32]
	ldp	x11, x12, [x19, #48]
	ldp	x13, x14, [x19, #64]
	ldp	x15, x16, [x19, #80]
	mov	x0, #0
	CHECK	"threads"
	b	9f

thread:
	mov	x22, #LOOPS
	add	x23, x19, #16
	add	x24, x19, #32
	add	x25, x19, #64
	// LDXR と STXR。64 回に 1 度、初めの試みの間に切り替わり、書けずにやり直す
thread_loop:
	mov	x26, x22
2:	ldaxr	x5, [x19]
	add	x5, x5, #1
	tst	x26, #63
	b.ne	3f
	mov	x26, #1
	mov	x8, #124		// sched_yield
	svc	#0
3:	stlxr	w6, x5, [x19]
	cbnz	w6, 2b
	// 組
4:	ldxp	x5, x6, [x23]
	add	x5, x5, #1
	add	x6, x6, #2
	stxp	w7, x5, x6, [x23]
	cbnz	w7, 4b
	// LDADD と、CAS の輪
	mov	x5, #5
	ldaddal	x5, x6, [x24]
	add	x7, x24, #8
	ldr	x5, [x7]
5:	mov	x6, x5
	add	x9, x5, #3
	casal	x5, x9, [x7]
	cmp	x5, x6
	b.ne	5b
	// SWP のロック。持ったまま切り替わることもある
	add	x7, x19, #48
6:	mov	w5, #1
	swpa	w5, w6, [x7]
	cbz	w6, 7f
	mov	x8, #124
	svc	#0
	b	6b
7:	ldr	x5, [x19, #56]
	and	x6, x22, #127
	cmp	x6, #100
	b.ne	8f
	mov	x8, #124
	svc	#0
8:	add	x5, x5, #7
	str	x5, [x19, #56]
	stlr	wzr, [x7]
	// CASP
	ldp	x10, x11, [x25]
1:	mov	x12, x10
	mov	x13, x11
	add	x14, x10, #1
	add	x15, x11, #9
	caspal	x10, x11, x14, x15, [x25]
	cmp	x10, x12
	ccmp	x11, x13, #0, eq
	b.ne	1b
	// 狭い物と、最大
	add	x7, x19, #80
	mov	w5, #1
	ldaddb	w5, w6, [x7]
	add	x7, x19, #88
	ldumax	x22, x6, [x7]
	subs	x22, x22, #1
	b.ne	thread_loop
	mov	x0, #0
	mov	x8, #93			// exit
	svc	#0
9:
