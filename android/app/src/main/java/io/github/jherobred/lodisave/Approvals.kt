package io.github.jherobred.lodisave

import android.content.Context
import android.util.Size
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import com.google.android.gms.tasks.Tasks
import com.google.mlkit.vision.common.InputImage
import com.google.mlkit.vision.face.FaceDetection
import com.google.mlkit.vision.face.FaceDetectorOptions
import kotlinx.coroutines.*

private fun Saved.faceKey() = "$uri:$added:$bytes"
private fun Context.reviews() = getSharedPreferences("faceReviews", Context.MODE_PRIVATE)
fun faceOrder(ctx: Context, item: Saved): String {
    val value = ctx.reviews().getString(item.faceKey(), null) ?: return "3"
    return when (value) {
        "-" -> "2"
        "?" -> "1"
        else -> "0" + value.lowercase()
    }
}

@Composable
fun Approvals(media: List<Saved>, gallery: List<Saved>, access: String) {
    val ctx = LocalContext.current
    val ink = LocalTokens.current.ink
    val veil = rememberVeil()
    val prefs = remember { ctx.reviews() }
    val hidden = Prefs(ctx).hiddenFromHome
    val photos = remember(media, gallery, veil, hidden) {
        (media + gallery).distinctBy { it.uri }.filter { it.cloud.isEmpty() && it.kind == "photo" && it.id.toString() !in hidden && !veil(it) }
    }
    var scanning by remember { mutableStateOf(false) }
    var status by remember { mutableStateOf("") }
    var revision by remember { mutableIntStateOf(0) }
    val pending = remember(photos, revision) { photos.filter { prefs.getString(it.faceKey(), null) == "?" } }
    LaunchedEffect(scanning, photos) {
        if (!scanning) return@LaunchedEffect
        var failures = 0
        try {
            val options = FaceDetectorOptions.Builder().setPerformanceMode(FaceDetectorOptions.PERFORMANCE_MODE_ACCURATE).build()
            FaceDetection.getClient(options).use { detector ->
                for ((index, photo) in photos.withIndex()) {
                    ensureActive()
                    if (prefs.contains(photo.faceKey())) continue
                    status = "Checking " + (index + 1) + " of " + photos.size
                    val result = withContext(Dispatchers.IO) {
                        runCatching {
                            val bitmap = ctx.contentResolver.loadThumbnail(photo.uri, Size(1024,1024), null)
                            Tasks.await(detector.process(InputImage.fromBitmap(bitmap, 0))).size
                        }.getOrNull()
                    }
                    if (result == null) failures++
                    else {
                        prefs.edit().putString(photo.faceKey(), if (result > 0) "?" else "-").apply()
                        if (result > 0 && index % 10 == 0) revision++
                    }
                }
            }
            status = "Scan complete · $failures unreadable"
        } catch (e: CancellationException) { throw e }
        catch (_: Exception) { status = "Face detection unavailable" }
        finally { scanning = false; revision++ }
    }
    LazyColumn(Modifier.fillMaxSize().statusBarsPadding().padding(horizontal = 18.dp),
        contentPadding = PaddingValues(bottom = 128.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        item {
            Text("Approvals", color = ink, style = MaterialTheme.typography.headlineMedium)
            Text("Phone media (accessible) · " + if (access == "none") "Allow Gallery access" else sizeText(gallery.sumOf { it.bytes }), color = ink)
            Text("LodiSave · " + sizeText(media.sumOf { it.bytes }), color = ink)
            Text("Scan local photos on this device. Suggestions come from filenames. Confirm only people you recognize.", color = ink)
            Button(onClick = { scanning = !scanning }) { Text(if (scanning) "Stop" else "Scan photos") }
            Text("$status · " + pending.size + " to review", color = ink)
        }
        items(pending, key = { it.faceKey() }) { photo ->
            val hint = Regex("@([A-Za-z0-9_.-]+)").find(photo.name)?.groupValues?.get(1).orEmpty()
            var name by remember(photo) { mutableStateOf(hint) }
            fun decide(value: String) {
                prefs.edit().putString(photo.faceKey(), value).apply()
                revision++
            }
            Column {
                rememberThumb(photo, big = true)?.let { Image(it, photo.name, Modifier.fillMaxWidth().height(230.dp)) }
                Text("Is this person in the photo?", color = ink)
                OutlinedTextField(name, { name = it.take(60) }, label = { Text("Name or handle") }, singleLine = true)
                Row {
                    Button(enabled = name.trim().any { it.isLetterOrDigit() }, onClick = { decide(name.trim()) }) { Text("Approve") }
                    TextButton(onClick = { decide("-") }) { Text("No") }
                }
            }
        }
    }
}
