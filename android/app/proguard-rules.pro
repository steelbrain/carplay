# Called from Rust through JNI by name and signature.
-keep class rs.carplay.receiver.Native { *; }
-keep interface rs.carplay.receiver.NativeCallbacks { *; }
-keepclassmembers class * implements rs.carplay.receiver.NativeCallbacks {
    public void on*(...);
}
