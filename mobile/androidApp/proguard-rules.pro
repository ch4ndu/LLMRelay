# ML Kit discovers these registrars from manifest metadata and invokes their
# no-argument constructors by reflection. The library keeps only the classes.
-keepclassmembers class com.google.mlkit.** implements com.google.firebase.components.ComponentRegistrar {
    public <init>();
}
