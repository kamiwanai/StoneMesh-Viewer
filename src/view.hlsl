cbuffer Params : register(b0) {
    float4 ax, ay, az;
    float4 tint;
};
struct Point {float4 pos:SV_POSITION; float3 local:TEXCOORD0; float2 uv:TEXCOORD1;};
Point vs(float3 pos:POSITION, float2 uv:TEXCOORD0) {
    Point o;
    float4 v=float4(pos,1);
    o.pos=float4(dot(v,ax),dot(v,ay),dot(v,az),1);
    o.local=pos; o.uv=uv;
    return o;
}
Texture2D tex;
SamplerState samp;
float4 ps(Point p):SV_TARGET {
    if(tint.w>0.5) {
        float4 c=tex.Sample(samp,p.uv);
        clip(c.a-0.18);
        return float4(c.rgb*tint.rgb,1);
    }
    float3 n=normalize(cross(ddx(p.local), ddy(p.local)));
    float tone=0.46+0.54*abs(dot(n,normalize(float3(0.35,0.84,0.52))));
    return float4(tint.rgb*tone,1);
}
