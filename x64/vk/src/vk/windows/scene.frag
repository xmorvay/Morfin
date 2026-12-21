#version 450
layout(set = 0, binding = 0) uniform sampler2D material;
layout(location = 0) in vec2 texcoord;
layout(location = 0) out vec4 color;
void main() {
    color = vec4(texture(material, fract(texcoord)).rgb, 1.0);
}
