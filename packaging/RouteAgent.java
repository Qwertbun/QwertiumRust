package msrp;

import java.lang.instrument.ClassFileTransformer;
import java.lang.instrument.Instrumentation;
import java.net.InetAddress;
import java.security.ProtectionDomain;
import java.util.Map;
import java.util.Set;
import jdk.internal.org.objectweb.asm.*;
import static jdk.internal.org.objectweb.asm.Opcodes.*;

/** Route only Mine Souls lookups in this JVM, keeping the hostname for TLS. */
public final class RouteAgent {
    public static void premain(String args, Instrumentation instrumentation) throws Exception {
        String[] config = args.split(",");
        InetAddress relay = InetAddress.getByName(config[0]);
        instrumentation.redefineModule(InetAddress.class.getModule(), Set.of(),
            Map.of("jdk.internal.org.objectweb.asm", Set.of(RouteAgent.class.getModule())),
            Map.of(), Set.of(), Map.of());
        var transformer = new Lookup(config, relay.getAddress());
        instrumentation.addTransformer(transformer, true);
        // Keep the transformer registered in case another agent retransforms InetAddress.
        instrumentation.retransformClasses(InetAddress.class);
        for (int i = 1; i < config.length; i++) {
            if (!InetAddress.getByName(config[i]).equals(relay)) {
                throw new IllegalStateException("Mine Souls routing unavailable");
            }
        }
    }

    private record Lookup(String[] config, byte[] address) implements ClassFileTransformer {
        @Override public byte[] transform(ClassLoader loader, String name, Class<?> type,
                                          ProtectionDomain domain, byte[] bytes) {
            if (type != InetAddress.class) return null;
            var reader = new ClassReader(bytes);
            var writer = new ClassWriter(reader, ClassWriter.COMPUTE_FRAMES);
            // Sealed InetAddress needs ASM9, whose constant is absent in the JDK 17 compiler.
            int visitorApi = InetAddress.class.isSealed() ? 9 << 16 : ASM8;
            reader.accept(new ClassVisitor(visitorApi, writer) {
                @Override public MethodVisitor visitMethod(int access, String method, String desc,
                                                            String signature, String[] exceptions) {
                    var target = super.visitMethod(access, method, desc, signature, exceptions);
                    if (!method.equals("getAllByName") ||
                        !desc.equals("(Ljava/lang/String;)[Ljava/net/InetAddress;")) return target;
                    return new MethodVisitor(visitorApi, target) {
                        @Override public void visitCode() {
                            super.visitCode();
                            // The bootstrap class must have no references to launcher classes.
                            Label relay = new Label(), original = new Label();
                            for (int i = 1; i < config.length; i++) {
                                for (String host : new String[]{config[i], config[i] + "."}) {
                                    visitLdcInsn(host);
                                    visitVarInsn(ALOAD, 0);
                                    visitMethodInsn(INVOKEVIRTUAL, "java/lang/String", "equalsIgnoreCase",
                                        "(Ljava/lang/String;)Z", false);
                                    visitJumpInsn(IFNE, relay);
                                }
                            }
                            visitJumpInsn(GOTO, original);
                            visitLabel(relay);
                            visitInsn(ICONST_1);
                            visitTypeInsn(ANEWARRAY, name);
                            visitInsn(DUP);
                            visitInsn(ICONST_0);
                            visitVarInsn(ALOAD, 0);
                            visitIntInsn(BIPUSH, address.length);
                            visitIntInsn(NEWARRAY, T_BYTE);
                            for (int i = 0; i < address.length; i++) {
                                visitInsn(DUP);
                                visitIntInsn(BIPUSH, i);
                                visitIntInsn(BIPUSH, address[i]);
                                visitInsn(BASTORE);
                            }
                            visitMethodInsn(INVOKESTATIC, name, "getByAddress",
                                "(Ljava/lang/String;[B)Ljava/net/InetAddress;", false);
                            visitInsn(AASTORE);
                            visitInsn(ARETURN);
                            visitLabel(original);
                        }
                    };
                }
            }, ClassReader.SKIP_FRAMES);
            return writer.toByteArray();
        }
    }
}
