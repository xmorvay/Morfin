#version 450
layout(location = 0) in vec3 position;
layout(location = 1) in vec2 uv;
layout(location = 0) out vec2 texcoord;
layout(push_constant) uniform Frame { vec4 x; vec4 y; vec4 z; } view;
void main() {
    vec4 p = vec4(position, 1.0);
    gl_Position = vec4(dot(p, view.x), dot(p, view.y), dot(p, view.z), 1.0);
    texcoord = uv;
}
