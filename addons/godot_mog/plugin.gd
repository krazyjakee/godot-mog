@tool
extends EditorPlugin

# The actual import logic lives in the Rust GDExtension class
# `MogImportPlugin`. This GDScript shim exists only to register/unregister it
# with the editor as it loads/unloads the addon.

var _importer: EditorImportPlugin


func _enter_tree() -> void:
	_importer = MogImportPlugin.new()
	add_import_plugin(_importer)


func _exit_tree() -> void:
	if _importer != null:
		remove_import_plugin(_importer)
		_importer = null
