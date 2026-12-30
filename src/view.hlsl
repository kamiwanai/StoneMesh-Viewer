cbuffer Params : register(b0) {
    float4 ax, ay, az;
    float4 tint;
    float showEdges;
};
struct Point {float4 pos:SV_POSITION; float3 local:TEXCOORD0; float2 uv:TEXCOORD1; float3 bary:TEXCOORD2;};
Point vs(float3 pos:POSITION, float2 uv:TEXCOORD0, uint hidden:HIDDEN, uint id:SV_VertexID) {
    Point o;
    float4 v=float4(pos,1);
    o.pos=float4(dot(v,ax),dot(v,ay),dot(v,az),1);
    o.local=pos; o.uv=uv;
    // A constant 1 keeps internal diagonals away from the zero contour.
    uint mask = hidden | (1u << (id % 3u));
    o.bary = float3(mask & 1u, (mask >> 1u) & 1u, (mask >> 2u) & 1u);
    return o;
}
Texture2D tex;
SamplerState samp;
float4 ps(Point p):SV_TARGET {
    float3 color;
    if(tint.w>0.5) {
        float4 c=tex.Sample(samp,p.uv);
        clip(c.a-0.18);
        color = c.rgb*tint.rgb;
    } else {
        float3 n=normalize(cross(ddx(p.local), ddy(p.local)));
        float tone=0.46+0.54*abs(dot(n,normalize(float3(0.35,0.84,0.52))));
        color = tint.rgb*tone;
    }
    if (showEdges > 0.5) {
        float3 dx = ddx(p.bary), dy = ddy(p.bary);
        float3 dist = p.bary / max(sqrt(dx*dx+dy*dy), 1e-7);
        float edge = 1 - smoothstep(0.12, 1.08, min(dist.x,min(dist.y,dist.z)));
        float ink = dot(color,float3(0.299,0.587,0.114)) < 0.23 ? 0.92 : 0.015;
        color = lerp(color, ink.xxx, edge*0.88);
    }
    return float4(color,1);
}
