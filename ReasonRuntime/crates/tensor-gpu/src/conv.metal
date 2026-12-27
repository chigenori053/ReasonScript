#include <metal_stdlib>
#include <metal_simdgroup_matrix>
using namespace metal;

// One SIMD group per tile. Only the current 8-row strip of the implicit
// patch matrix is materialized. Gradients use float, including scaled dY.
kernel void simd_matmul(device const Scalar *a [[buffer(0)]],
                        device const Scalar *b [[buffer(1)]],
                        device float *out [[buffer(2)]],
                        constant uint *p [[buffer(3)]],
                        device atomic_uint *invalid [[buffer(4)]],
                        device const float *bias [[buffer(5)]],
                        uint2 tile [[threadgroup_position_in_grid]],
                        uint lane [[thread_index_in_simdgroup]]) {
    constexpr uint T=TILE, R=T/8;
    const uint ci=p[1], co=p[2], ih=p[8], iw=p[9], oh=p[10], ow=p[11];
    const uint taps=SPECIAL ? 9:p[12]*p[13], area=oh*ow;
    const uint rows=DX ? ci:co, cols=DW ? ci:(DX ? ih*iw:area);
    const uint plane=tile.y*T/rows, y=tile.y*T%rows, x=tile.x*T;
    const uint depth=DW ? p[0]/co:(DX ? co:ci)*taps;
    threadgroup Scalar strip[8*T], filter[8*T];
    threadgroup float result[T*T];
    simdgroup_float8x8 acc[R][R];
    for(uint r=0;r<R;r++)
        for(uint c=0;c<R;c++)
            acc[r][c]=make_filled_simdgroup_matrix<float,8,8>(0.0f);
    for(uint j=0;j<depth;j+=8) {
        simdgroup_matrix<Scalar,8,8> left[R], right[R];
        simdgroup_barrier(mem_flags::mem_threadgroup);
        // A group of eight lanes reads adjacent half activations. The
        // row-aligned strip never crosses a batch or image row. Keep dY
        // and accumulation in float so scaled gradients retain their range.
        if(STRIP_DW) {
            const uint base=j%area;
            const uint v=base/iw+plane/3-1;
            const uint u=base%iw+plane%3-1+lane%8;
            const uint spatial=v*iw+u;
            const uint batch=j/area;
            const device half *src=reinterpret_cast<device const half*>(b);
            for(uint l=lane;l<8*T;l+=32) {
                const uint offset=(batch*ci+x+l/8)*area;
                strip[l]=(v<ih && u<iw) ? float(src[offset+spatial]):0.0f;
            }
        } else for(uint l=lane;l<8*T;l+=32) {
            uint d=j+l/T, col=x+l%T;
            uint tap=DW ? plane:d%taps;
            uint batch=DW ? d/area:plane;
            uint channel=DW ? col:d/taps;
            uint pos=DW ? d%area:col;
            uint sy=tap/p[13]*p[18], sx=tap%p[13]*p[19];
            bool valid=true;
            uint v,u;
            if(SPECIAL) {
                v=col/iw+tap/3-1;
                u=col%iw+tap%3-1;
                valid=v<ih && u<iw;
            } else if(DX) {
                v=pos/iw+p[16]-sy;
                u=pos%iw+p[17]-sx;
                valid=pos/iw+p[16]>=sy && pos%iw+p[17]>=sx && v%p[14]==0 && u%p[15]==0;
                v/=p[14]; u/=p[15];
                valid=valid && v<oh && u<ow;
                filter[l]=a[(channel*ci+y+l%T)*taps+tap];
            } else {
                v=pos/ow*p[14]+sy-p[16];
                u=pos%ow*p[15]+sx-p[17];
                valid=v<ih && u<iw;
            }
            uint index=DX ? ((batch*co+channel)*oh+v)*ow+u:
                            ((batch*ci+channel)*ih+v)*iw+u;
            if(PACKED) strip[l]=valid ? float(reinterpret_cast<device const half*>(b)[index]):0.0f;
            else strip[l]=valid ? b[index]:Scalar(0);
        }
        simdgroup_barrier(mem_flags::mem_threadgroup);
        for(uint t=0;t<R;t++) {
            uint row=y+t*8;
            if(DX) simdgroup_load(left[t],filter+t*8,T,ulong2(0),true);
            else if(DW) simdgroup_load(left[t],a+((j/area)*co+row)*area+j%area,area);
            else simdgroup_load(left[t],a+row*depth+j,depth);
            if(STRIP_DW) simdgroup_load(right[t],strip+t*64,8,ulong2(0),true);
            else simdgroup_load(right[t],strip+t*8,T);
        }
        for(uint r=0;r<R;r++)
            for(uint c=0;c<R;c++)
                simdgroup_multiply_accumulate(acc[r][c],left[r],right[c],acc[r][c]);
    }
    for(uint r=0;r<R;r++)
        for(uint c=0;c<R;c++)
            simdgroup_store(acc[r][c],result+r*8*T+c*8,T);
    simdgroup_barrier(mem_flags::mem_threadgroup);
    for(uint l=lane;l<T*T;l+=32) {
        uint row=y+l/T, col=x+l%T;
        uint i=DW ? (row*ci+col)*taps+plane:(plane*rows+row)*cols+col;
        float value=result[l]+(p[5] ? bias[row]:0.0f);
        out[i]=value;
        if((as_type<uint>(value)&0x7f800000u)==0x7f800000u)
            atomic_fetch_min_explicit(invalid+p[4],i,memory_order_relaxed);
    }
}
