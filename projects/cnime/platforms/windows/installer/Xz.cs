using System;
using System.IO;
using System.Runtime.CompilerServices;

// Decoder for the .xz files that 7-Zip writes for the payload (docs/124): one stream of LZMA2
// blocks. The integrity checks inside the stream are skipped because every caller compares the
// decoded file with its SHA-256; the structure is checked strictly, so a damaged payload fails
// with InvalidDataException instead of producing a file.
internal static class Xz
{
    static readonly byte[] Magic = { 0xFD, 0x37, 0x7A, 0x58, 0x5A, 0x00 };
    const int LzmaFilter = 0x21;

    // Decodes a complete stream that must produce exactly `bytes` bytes.
    internal static byte[] Decode(byte[] input, long bytes)
    {
        if (bytes < 0 || bytes > Int32.MaxValue - 64) throw new InvalidDataException("An xz payload file is too large.");
        var output = new byte[bytes];
        if (input.Length < 12) throw Corrupt();
        for (int index = 0; index < Magic.Length; index++) if (input[index] != Magic[index]) throw Corrupt();
        if (input[6] != 0 || (input[7] & 0xF0) != 0) throw Corrupt();
        int check = input[7] & 0x0F;
        int checkBytes = check == 0 ? 0 : 4 << ((check - 1) / 3);
        int position = 12;
        int written = 0;
        while (true) {
            Need(input, position, 1);
            if (input[position] == 0) break;
            int headerBytes = (input[position] + 1) * 4;
            Need(input, position, headerBytes);
            int headerEnd = position + headerBytes - 4;
            int flags = input[position + 1];
            if ((flags & 0x3F) != 0) throw new InvalidDataException("Unsupported xz block: only one LZMA2 filter is expected.");
            int field = position + 2;
            long packedSize = (flags & 0x40) != 0 ? Number(input, ref field) : -1;
            long unpackedSize = (flags & 0x80) != 0 ? Number(input, ref field) : -1;
            if (Number(input, ref field) != LzmaFilter || Number(input, ref field) != 1) throw new InvalidDataException("Unsupported xz filter.");
            Need(input, field, 1);
            if (input[field++] > 40 || field > headerEnd) throw Corrupt();
            for (; field < headerEnd; field++) if (input[field] != 0) throw Corrupt();
            position += headerBytes;
            int start = position;
            int blockStart = written;
            position = Lzma2(input, position, output, ref written);
            if ((packedSize >= 0 && position - start != packedSize) || (unpackedSize >= 0 && written - blockStart != unpackedSize)) throw Corrupt();
            while ((position & 3) != 0) { Need(input, position, 1); if (input[position++] != 0) throw Corrupt(); }
            position += checkBytes;
        }
        if (written != output.Length) throw Corrupt();
        return output;
    }

    // Chunks of one LZMA2 stream; returns the position after its end marker.
    static int Lzma2(byte[] input, int position, byte[] output, ref int written)
    {
        var lzma = new Lzma(output);
        bool needReset = true;
        bool needProperties = true;
        int dictionaryStart = written;
        while (true) {
            Need(input, position, 1);
            int control = input[position++];
            if (control == 0) return position;
            if (control >= 0xE0 || control == 1) {
                needReset = false;
                needProperties = true;
                dictionaryStart = written;
            }
            else if (needReset) throw Corrupt();
            if (control >= 0x80) {
                Need(input, position, 4);
                int unpacked = ((control & 0x1F) << 16) + (input[position] << 8) + input[position + 1] + 1;
                int packed = (input[position + 2] << 8) + input[position + 3] + 1;
                position += 4;
                if (control >= 0xC0) {
                    Need(input, position, 1);
                    lzma.Properties(input[position++]);
                    needProperties = false;
                }
                else if (needProperties) throw Corrupt();
                if (control >= 0xA0) lzma.Reset();
                Need(input, position, packed);
                if (unpacked > output.Length - written) throw Corrupt();
                lzma.Chunk(input, position, packed, dictionaryStart, written, unpacked);
                position += packed;
                written += unpacked;
            }
            else {
                if (control > 2) throw Corrupt();
                Need(input, position, 2);
                int size = (input[position] << 8) + input[position + 1] + 1;
                position += 2;
                Need(input, position, size);
                if (size > output.Length - written) throw Corrupt();
                Buffer.BlockCopy(input, position, output, written, size);
                position += size;
                written += size;
            }
        }
    }

    static long Number(byte[] input, ref int position)
    {
        long value = 0;
        for (int shift = 0; shift < 63; shift += 7) {
            Need(input, position, 1);
            int part = input[position++];
            value |= (long)(part & 0x7F) << shift;
            if ((part & 0x80) == 0) return value;
        }
        throw Corrupt();
    }

    static void Need(byte[] input, int position, int count)
    {
        if (count < 0 || position > input.Length - count) throw Corrupt();
    }

    internal static InvalidDataException Corrupt()
    {
        return new InvalidDataException("The payload is damaged (xz data).");
    }

    // The LZMA decoder, writing into the whole output so the window is everything decoded so far.
    sealed class Lzma
    {
        const int States = 12;
        const int EndPositionModel = 14;
        const int AlignBits = 4;

        readonly byte[] output;
        readonly ushort[] isMatch = new ushort[States << 4];
        readonly ushort[] isRep = new ushort[States];
        readonly ushort[] isRepG0 = new ushort[States];
        readonly ushort[] isRepG1 = new ushort[States];
        readonly ushort[] isRepG2 = new ushort[States];
        readonly ushort[] isRep0Long = new ushort[States << 4];
        readonly ushort[] slot = new ushort[4 << 6];
        readonly ushort[] special = new ushort[128 - EndPositionModel];
        readonly ushort[] align = new ushort[1 << AlignBits];
        readonly ushort[] length = new ushort[2 + 256 + 256];
        readonly ushort[] repLength = new ushort[2 + 256 + 256];
        ushort[] literals;
        int lc, lpMask, pbMask;
        int state;
        uint rep0, rep1, rep2, rep3;

        byte[] input;
        int next;
        int end;
        uint range;
        uint code;

        internal Lzma(byte[] output) { this.output = output; }

        internal void Properties(int value)
        {
            if (value >= 9 * 5 * 5) throw Corrupt();
            lc = value % 9;
            int lp = value / 9 % 5;
            int pb = value / 45;
            if (lc + lp > 4) throw Corrupt();
            lpMask = (1 << lp) - 1;
            pbMask = (1 << pb) - 1;
            literals = new ushort[0x300 << (lc + lp)];
        }

        internal void Reset()
        {
            foreach (ushort[] probabilities in new[] { isMatch, isRep, isRepG0, isRepG1, isRepG2, isRep0Long, slot, special, align, length, repLength, literals })
                for (int index = 0; index < probabilities.Length; index++) probabilities[index] = 1024;
            state = 0;
            rep0 = rep1 = rep2 = rep3 = 0;
        }

        internal void Chunk(byte[] input, int start, int packed, int dictionaryStart, int position, int unpacked)
        {
            if (packed < 5 || input[start] != 0) throw Corrupt();
            this.input = input;
            end = start + packed;
            code = (uint)(input[start + 1] << 24 | input[start + 2] << 16 | input[start + 3] << 8 | input[start + 4]);
            range = 0xFFFFFFFF;
            next = start + 5;
            int limit = position + unpacked;
            while (position < limit) {
                int seen = position - dictionaryStart;
                int posState = seen & pbMask;
                if (Bit(isMatch, (state << 4) + posState) == 0) {
                    int previous = seen > 0 ? output[position - 1] : 0;
                    int offset = 0x300 * (((seen & lpMask) << lc) + (previous >> (8 - lc)));
                    int symbol = 1;
                    if (state >= 7) {
                        int match = output[position - (int)rep0 - 1];
                        do {
                            int matchBit = (match >> 7) & 1;
                            match <<= 1;
                            int bit = Bit(literals, offset + ((1 + matchBit) << 8) + symbol);
                            symbol = (symbol << 1) | bit;
                            if (bit != matchBit) break;
                        } while (symbol < 0x100);
                    }
                    while (symbol < 0x100) symbol = (symbol << 1) | Bit(literals, offset + symbol);
                    output[position++] = (byte)symbol;
                    state = state < 4 ? 0 : state < 10 ? state - 3 : state - 6;
                    continue;
                }
                int count;
                if (Bit(isRep, state) == 0) {
                    rep3 = rep2;
                    rep2 = rep1;
                    rep1 = rep0;
                    count = Length(length, posState);
                    state = state < 7 ? 7 : 10;
                    rep0 = Distance(count);
                }
                else {
                    if (Bit(isRepG0, state) == 0) {
                        if (Bit(isRep0Long, (state << 4) + posState) == 0) {
                            if (rep0 >= (uint)seen) throw Corrupt();
                            state = state < 7 ? 9 : 11;
                            output[position] = output[position - (int)rep0 - 1];
                            position++;
                            continue;
                        }
                    }
                    else {
                        uint distance;
                        if (Bit(isRepG1, state) == 0) distance = rep1;
                        else {
                            if (Bit(isRepG2, state) == 0) distance = rep2;
                            else {
                                distance = rep3;
                                rep3 = rep2;
                            }
                            rep2 = rep1;
                        }
                        rep1 = rep0;
                        rep0 = distance;
                    }
                    count = Length(repLength, posState);
                    state = state < 7 ? 8 : 11;
                }
                count += 2;
                if (rep0 >= (uint)seen || count > limit - position) throw Corrupt();
                int from = position - (int)rep0 - 1;
                for (int index = 0; index < count; index++) output[position + index] = output[from + index];
                position += count;
            }
            // A chunk ends exactly where the encoder flushed its range coder.
            if (next != end || code != 0) throw Corrupt();
        }

        uint Distance(int count)
        {
            int slotIndex = Tree(slot, (count < 4 ? count : 3) << 6, 6);
            if (slotIndex < 4) return (uint)slotIndex;
            int direct = (slotIndex >> 1) - 1;
            uint distance = (uint)((2 | (slotIndex & 1)) << direct);
            if (slotIndex < EndPositionModel) return distance + (uint)Reverse(special, (int)distance - slotIndex - 1, direct);
            return distance + (Direct(direct - AlignBits) << AlignBits) + (uint)Reverse(align, 0, AlignBits);
        }

        int Length(ushort[] probabilities, int posState)
        {
            if (Bit(probabilities, 0) == 0) return Tree(probabilities, 2 + (posState << 3), 3);
            if (Bit(probabilities, 1) == 0) return 8 + Tree(probabilities, 2 + 128 + (posState << 3), 3);
            return 16 + Tree(probabilities, 2 + 256, 8);
        }

        int Tree(ushort[] probabilities, int offset, int bits)
        {
            int symbol = 1;
            for (int index = 0; index < bits; index++) symbol = (symbol << 1) | Bit(probabilities, offset + symbol);
            return symbol - (1 << bits);
        }

        int Reverse(ushort[] probabilities, int offset, int bits)
        {
            int node = 1;
            int symbol = 0;
            for (int index = 0; index < bits; index++) {
                int bit = Bit(probabilities, offset + node);
                node = (node << 1) | bit;
                symbol |= bit << index;
            }
            return symbol;
        }

        uint Direct(int bits)
        {
            uint value = 0;
            for (int index = 0; index < bits; index++) {
                range >>= 1;
                code -= range;
                uint mask = 0 - (code >> 31);
                code += range & mask;
                value = (value << 1) + (mask + 1);
                Normalize();
            }
            return value;
        }

        [MethodImpl(MethodImplOptions.AggressiveInlining)]
        int Bit(ushort[] probabilities, int index)
        {
            uint probability = probabilities[index];
            uint bound = (range >> 11) * probability;
            int bit;
            if (code < bound) {
                range = bound;
                probabilities[index] = (ushort)(probability + ((2048 - probability) >> 5));
                bit = 0;
            }
            else {
                range -= bound;
                code -= bound;
                probabilities[index] = (ushort)(probability - (probability >> 5));
                bit = 1;
            }
            Normalize();
            return bit;
        }

        [MethodImpl(MethodImplOptions.AggressiveInlining)]
        void Normalize()
        {
            if (range >= 1u << 24) return;
            if (next >= end) Fail();
            range <<= 8;
            code = (code << 8) | input[next++];
        }

        [MethodImpl(MethodImplOptions.NoInlining)]
        static void Fail()
        {
            throw Corrupt();
        }
    }
}
