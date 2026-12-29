
// 周の終わり。prelude.S を参照。
	adr	x19, rounds
	ldr	x0, [x19, #8]
	mov	sp, x0
	ldp	x20, x21, [x19, #16]		// 済んだ周の数、書き出した周の数
	add	x20, x20, #1
	cmp	x21, #WRITTEN_ROUNDS
	b.eq	2f
	add	x21, x21, #1
	mrs	x2, tpidr_el0
	adr	x1, records
	sub	x2, x2, x1
	bl	write
	adr	x1, data
	mov	x2, #DATA_SIZE
	bl	write
2:	stp	x20, x21, [x19, #16]
	ldr	x0, [x19]
	cmp	x20, x0
	b.lo	round
	mov	x0, #0
exit:
	mov	x8, #93
	svc	#0

// x1 から x2 バイトを、全て標準出力に書く
write:
	cbz	x2, 1f
	mov	x0, #1
	mov	x8, #64
	svc	#0
	cmp	x0, #0
	b.le	2f
	add	x1, x1, x0
	sub	x2, x2, x0
	b	write
1:	ret
2:	mov	x0, #1
	b	exit

	.bss
	.balign	16
rounds:	.zero	32		// 動かす周の数、sp、済んだ周の数、書き出した周の数
	.balign	4096
data:	.zero	DATA_SIZE / 2
page2:	.zero	DATA_SIZE / 2
records:
	.zero	RECORD_SIZE * MAX_RECORDS
