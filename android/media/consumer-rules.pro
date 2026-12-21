# UniFFI's bindings reach the native library through JNA, which looks classes and fields up by name.
-keep class com.sun.jna.** { *; }
-keep class * extends com.sun.jna.** { *; }
-keep class dev.tgd.ffi.** { *; }
# manganis calls MediaBridge from Rust over JNI by name.
-keep class dev.tgd.media.MediaBridge { *; }
# JNA's AWT helpers reference desktop classes Android lacks; never called on Android.
-dontwarn java.awt.**
