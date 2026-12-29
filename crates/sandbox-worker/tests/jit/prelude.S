// ゲストで動く差分テストの、始まりの部分。jit/guest.rs が、この後に cases/ の 1 つと epilogue.S をつなぐ。
//
// ケースは、命令を動かし、CHECK "名前" でその時点のレジスタを記録する。名前は 16 バイトまで。記録する前に
// 上書きした結果は、間違っていても見つからない。
// - x0〜x30、v0〜v31、NZCV、FPCR、FPSR は、周の始めに決まった値になる (この下)。メモリは前の周のまま残る
// - 読み書きには data (4 KiB) と、その次のページの page2 (4 KiB) を使う。周の終わりに全体を記録する
// - 結果が時刻や割り込みで変わる物は、記録する前にレジスタから消す
// - CHECK は x30 を壊し、TPIDR_EL0 を記録の位置に使う。書き換えたら、CHECK の前に戻す
//
// go-linux の internal/kernel/testdata/translate/insns.S を手本にした (MIT、LICENSE-go-linux)。

	// 始めの FIRST_ROUNDS 周と最後の 1 周だけ、記録を書き出す (guest.rs と同じ)。途中の周は、動かすだけになる
	.equ	FIRST_ROUNDS, 3
	.equ	DATA_SIZE, 8192
	.equ	RECORD_SIZE, 816
	.equ	MAX_RECORDS, 256

	.arch_extension crc
	.arch_extension aes
	.arch_extension sha2
	.arch_extension sha3
	.arch_extension lse
	.arch_extension dotprod

.macro CHECK name
	bl	check
9001:	.ascii	"\name"
	.zero	16 - (. - 9001b)
.endm

	.text
	.globl	_start
// 引数は周の数 (10 進数で、FIRST_ROUNDS より大きい)
_start:
	ldr	x0, [sp, #16]
	mov	x1, #0
	mov	x3, #10
1:	ldrb	w2, [x0], #1
	cbz	w2, 2f
	sub	w2, w2, #'0'
	madd	x1, x1, x3, x2
	b	1b
2:	adr	x0, rounds
	str	x1, [x0]
	mov	x1, sp
	str	x1, [x0, #8]

round:
	adr	x0, records
	msr	tpidr_el0, x0
	msr	fpcr, xzr
	msr	fpsr, xzr
	adr	x30, first_v
	.irp	n, 0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30
	ldr	q\n, [x30], #16
	.endr
	.irp	n, 1, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23, 25, 27, 29, 31
	ldr	q\n, [x30], #16
	.endr
	adr	x30, first_x
	ldp	x0, x1, [x30]
	ldp	x2, x3, [x30, #16]
	ldp	x4, x5, [x30, #32]
	ldp	x6, x7, [x30, #48]
	ldp	x8, x9, [x30, #64]
	ldp	x10, x11, [x30, #80]
	ldp	x12, x13, [x30, #96]
	ldp	x14, x15, [x30, #112]
	ldp	x16, x17, [x30, #128]
	ldp	x18, x19, [x30, #144]
	ldp	x20, x21, [x30, #160]
	ldp	x22, x23, [x30, #176]
	ldp	x24, x25, [x30, #192]
	ldp	x26, x27, [x30, #208]
	ldp	x28, x29, [x30, #224]
	msr	nzcv, xzr
	mov	x30, #0x3030
	b	case

	.balign	16
first_x:
	.quad	0x8444333322221111, -7, 0xfffe000000000000, 0x7fffffff
	.quad	0x80000000, 3, -1, 0x1234
	.quad	0x5555555555555555, 0x0f0f0f0f0f0f0f0f, 10, 0x7f
	.quad	0xff00, 1, 64, 0x8000000000000000
	.quad	0x1616, 0x1717, 0x1818, 0x1919
	.quad	-0x2020, 0x2121, 0x2222, 0x2323
	.quad	0x2424, 0xabcd0000, -26, 0x2727
	.quad	0x2828, 0x2929
	.balign	16
first_v:
	// 小数として読むと、普通の数、0、無限、NaN、非正規化数など
	.quad	0x3ff0000000000000, 0xbff8000000000000
	.quad	0x4008000000000000, 0x3fe0000000000000
	.quad	0x0000000000000000, 0x8000000000000000
	.quad	0x7ff0000000000000, 0xfff0000000000000
	.quad	0x7ff8000000000123, 0x7ff4000000000000
	.quad	0x0000000000000001, 0x7fefffffffffffff
	.quad	0x3f800000bfc00000, 0x7f8000007fc00001
	.quad	0x0123456789abcdef, 0xfedcba9876543210
	.quad	0x8080808080808080, 0x7f7f7f7f7f7f7f7f
	.quad	0xffffffffffffffff, 0x0000000000000000
	.quad	0x00ff00ff00ff00ff, 0xff00ff00ff00ff00
	.quad	0x8000800080008000, 0x7fff7fff7fff7fff
	.quad	0x8000000080000000, 0x7fffffff7fffffff
	.quad	0x43e0000000000000, 0xc3e0000000000000
	.quad	0x4024000000000000, 0xc059000000000000
	.quad	0x1111111122222222, 0x3333333344444444
	// 16〜31 本目
	.irp	n, 1, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23, 25, 27, 29, 31
	.quad	0x0101010101010101 * \n, 0x9e3779b97f4a7c15 + \n
	.endr

// 呼んだ所の後にある名前と、レジスタを記録する。壊すのは x30 だけ。
// 並びは、名前 16 バイトの後に、kw_emu.h の struct kw_regs と同じ (pc は、この CHECK の場所)
check:
	stp	x0, x1, [sp, #-16]!
	mrs	x0, tpidr_el0
	str	x2, [x0, #32]
	ldp	x1, x2, [x30]
	stp	x1, x2, [x0], #16
	ldr	x2, [x0, #16]
	str	x3, [x0, #24]
	stp	x4, x5, [x0, #32]
	stp	x6, x7, [x0, #48]
	stp	x8, x9, [x0, #64]
	stp	x10, x11, [x0, #80]
	stp	x12, x13, [x0, #96]
	stp	x14, x15, [x0, #112]
	stp	x16, x17, [x0, #128]
	stp	x18, x19, [x0, #144]
	stp	x20, x21, [x0, #160]
	stp	x22, x23, [x0, #176]
	stp	x24, x25, [x0, #192]
	stp	x26, x27, [x0, #208]
	stp	x28, x29, [x0, #224]
	str	x30, [x0, #240]
	str	x30, [x0, #256]
	add	x1, sp, #16
	str	x1, [x0, #248]
	mrs	x1, nzcv
	str	w1, [x0, #264]
	mrs	x1, fpcr
	str	w1, [x0, #268]
	mrs	x1, fpsr
	str	x1, [x0, #272]
	str	xzr, [x0, #280]
	add	x1, x0, #288
	stp	q0, q1, [x1], #32
	stp	q2, q3, [x1], #32
	stp	q4, q5, [x1], #32
	stp	q6, q7, [x1], #32
	stp	q8, q9, [x1], #32
	stp	q10, q11, [x1], #32
	stp	q12, q13, [x1], #32
	stp	q14, q15, [x1], #32
	stp	q16, q17, [x1], #32
	stp	q18, q19, [x1], #32
	stp	q20, q21, [x1], #32
	stp	q22, q23, [x1], #32
	stp	q24, q25, [x1], #32
	stp	q26, q27, [x1], #32
	stp	q28, q29, [x1], #32
	stp	q30, q31, [x1], #32
	ldr	x1, [sp]
	str	x1, [x0]
	ldr	x1, [sp, #8]
	str	x1, [x0, #8]
	add	x0, x0, #RECORD_SIZE - 16
	msr	tpidr_el0, x0
	ldp	x0, x1, [sp], #16
	add	x30, x30, #16
	ret

	.balign	16
case:
