//go:build ((darwin || linux) && cgo) || windows

package model

// Fixed OpenCL C / Metal helper. Each thread unpacks only the weight it
// multiplies. Matching unpack() here avoids staging a second FP32 matrix.
// The two backends define GLOBAL and AS_FLOAT for their own address space
// and bit-cast syntax. Decode binary16 without requiring an FP16 extension.
const packedShader = `
inline uint u16le(GLOBAL const uchar *p) {
    return (uint)(p[0]) | ((uint)(p[1]) << 8);
}
inline float binary16(GLOBAL const uchar *p) {
    uint bits=u16le(p), sign=(bits&32768)<<16, frac=bits&1023, e=(bits>>10)&31;
    if (!e) return (bits&32768 ? -1.0f : 1.0f)*(float)(frac)*0x1p-24f;
    return AS_FLOAT(sign | ((e+112)<<23) | (frac<<13));
}
inline float weight(GLOBAL const uchar *w, uint i, uint kind) {
    if (kind==0) return ((GLOBAL const float *)w)[i];
    if (kind==1) return binary16(w+2*i);
    if (kind==30) return AS_FLOAT(u16le(w+2*i)<<16);
    uint j=i%32;
    if (kind==8) {
        w+=34*(i/32);
        return binary16(w)*(float)((char)w[2+j]);
    }
    if (kind<8) {
        // Q4_0, Q4_1, Q5_0, Q5_1
        bool five=kind>=6, affine=kind==3 || kind==7;
        uint header=affine ? 4 : 2, shift=five ? 4 : 0;
        w+=(16+header+shift)*(i/32);
        int q=(w[header+shift+j%16]>>(4*(j/16)))&15;
        if (five) q|=((w[header+j/8]>>(j%8))&1)<<4;
        if (affine) return binary16(w)*(float)(q)+binary16(w+2);
        return binary16(w)*(float)(q-(five ? 16 : 8));
    }
    uint g=(i/32)%8;
    if (kind==14) {
        // Q6_K
        w+=210*(i/256);
        int q=(w[64*(g/4)+32*(g%2)+j]>>(4*((g/2)%2)))&15;
        q|=((w[128+32*(g/4)+j]>>(2*(g%4)))&3)<<4;
        return binary16(w+208)*(float)((char)w[192+2*g+j/16])*(float)(q-32);
    }
    // Q4_K and Q5_K
    bool five=kind==13;
    w+=(five ? 176 : 144)*(i/256);
    uint a,b;
    if (g<4) {
        a=w[4+g]&63; b=w[8+g]&63;
    } else {
        a=(w[8+g]&15)|((w[g]>>6)<<4);
        b=(w[8+g]>>4)|((w[4+g]>>6)<<4);
    }
    uint q=(w[(five ? 48 : 16)+32*(g/2)+j]>>(4*(g%2)))&15;
    if (five) q|=((w[16+j]>>g)&1)<<4;
    return binary16(w)*(float)(a)*(float)(q)-binary16(w+2)*(float)(b);
}
`
