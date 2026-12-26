@file:OptIn(ExperimentalMaterial3Api::class, ExperimentalMaterial3ExpressiveApi::class)

package dev.felixb.hey

import android.content.ActivityNotFoundException
import android.os.Build
import androidx.core.content.FileProvider
import java.io.File
import java.io.IOException
import android.content.Intent
import android.os.Bundle
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.calculateEndPadding
import androidx.compose.foundation.layout.calculateStartPadding
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExperimentalMaterial3ExpressiveApi
import androidx.compose.material3.DrawerValue
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.SmallFloatingActionButton
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.ModalDrawerSheet
import androidx.compose.material3.ModalNavigationDrawer
import androidx.compose.material3.rememberDrawerState
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.LoadingIndicator
import androidx.compose.material3.MaterialExpressiveTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        // Do not leave private threads in the system's task switcher preview.
        if (Build.VERSION.SDK_INT >= 33) setRecentsScreenshotEnabled(false)
        else window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        val model = ViewModelProvider(this)[HeyModel::class.java]
        // A recreated activity still holds the intent it already handled.
        if (savedInstanceState == null) openFrom(intent)
        setContent { HeyTheme { HeyApp(model) } }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        openFrom(intent)
    }

    private fun openFrom(intent: Intent) {
        threadId(intent.getStringExtra(THREAD_EXTRA))?.let { ViewModelProvider(this)[HeyModel::class.java].openThread(it) }
    }
}

@Composable
private fun HeyTheme(content: @Composable () -> Unit) {
    val context = LocalContext.current
    val dark = isSystemInDarkTheme()
    val colors = if (Build.VERSION.SDK_INT >= 31) {
        if (dark) dynamicDarkColorScheme(context) else dynamicLightColorScheme(context)
    } else {
        if (dark) darkColorScheme() else lightColorScheme()
    }
    MaterialExpressiveTheme(colorScheme = colors, content = content)
}

@Composable
private fun HeyApp(model: HeyModel) {
    val state by model.state.collectAsStateWithLifecycle(minActiveState = Lifecycle.State.RESUMED)
    LifecycleResumeEffect(model) {
        model.setForeground(true)
        onPauseOrDispose { model.setForeground(false) }
    }
    val selected = state.selected
    val current = selected?.let { row -> state.threads?.firstOrNull { it.id == row.id } ?: row }
    var threadMenu by remember(selected?.id) { mutableStateOf(false) }
    var conversationAction by remember { mutableStateOf<Pair<ThreadSummary, ConversationAction>?>(null) }
    val openAction = { row: ThreadSummary, action: ConversationAction ->
        conversationAction = row to action
    }
    var settings by rememberSaveable { mutableStateOf(false) }
    val drawer = rememberDrawerState(DrawerValue.Closed)
    val scope = rememberCoroutineScope()
    val keyboard = LocalSoftwareKeyboardController.current
    val focus = LocalFocusManager.current
    LaunchedEffect(drawer.targetValue) {
        if (drawer.targetValue == DrawerValue.Open) {
            focus.clearFocus(force = true)
            keyboard?.hide()
        }
    }
    BoxWithConstraints(Modifier.fillMaxSize()) {
        val wide = maxWidth >= 760.dp
        val connected = state.host != null
        LaunchedEffect(wide, connected) {
            if (!connected || wide) drawer.snapTo(DrawerValue.Closed)
        }
        val newChat = {
            keyboard?.hide()
            model.select(null)
            if (!wide) scope.launch { drawer.close() }
            Unit
        }
        val chat: @Composable () -> Unit = {
            val showThread = connected && selected != null
            Scaffold(contentWindowInsets = WindowInsets.safeDrawing, topBar = {
                val surface = MaterialTheme.colorScheme.surface
                val density = LocalDensity.current
                val statusTop = WindowInsets.statusBars.getTop(density).toFloat()
                val controlHeight = 48.dp
                val fadeTail = 48.dp
                val controlBottom = statusTop + with(density) { controlHeight.toPx() }
                val fadeEnd = controlBottom + with(density) { fadeTail.toPx() }
                // Keep the transcript visible even at the edge, with no solid band behind the controls.
                val fade = if (showThread) Modifier.background(Brush.verticalGradient(
                    0f to surface.copy(alpha = .88f),
                    (statusTop / fadeEnd) to surface.copy(alpha = .76f),
                    (controlBottom / fadeEnd) to surface.copy(alpha = .42f),
                    1f to surface.copy(alpha = 0f),
                    endY = fadeEnd,
                )).padding(bottom = fadeTail) else Modifier
                TopAppBar(
                    modifier = fade,
                    colors = if (showThread) TopAppBarDefaults.topAppBarColors(containerColor = Color.Transparent)
                        else TopAppBarDefaults.topAppBarColors(),
                    expandedHeight = if (showThread) controlHeight else TopAppBarDefaults.TopAppBarExpandedHeight,
                    title = {
                        val modes = listOfNotNull("Plan mode".takeIf { state.transcript?.planning == true },
                            "Goal".takeIf { state.transcript?.goal != null })
                        if (showThread && modes.isNotEmpty()) Text(modes.joinToString(" · "), style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.tertiary)
                    },
                    navigationIcon = {
                        if (connected && !wide) IconButton(
                            onClick = { scope.launch { drawer.open() } },
                            modifier = Modifier.padding(start = if (showThread) 12.dp else 0.dp),
                            colors = IconButtonDefaults.iconButtonColors(
                                containerColor = if (showThread) MaterialTheme.colorScheme.surfaceContainerHighest else Color.Transparent,
                            ),
                        ) { ChatIcon(ChatGlyph.Conversations, "Open conversations") }
                    },
                    actions = {
                        if (current != null) Box(Modifier.padding(end = 12.dp)) {
                            IconButton(onClick = { threadMenu = true }, colors = IconButtonDefaults.iconButtonColors(
                                containerColor = MaterialTheme.colorScheme.surfaceContainerHighest),
                            ) { ChatIcon(ChatGlyph.More, "Conversation actions") }
                            ConversationMenu(current, threadMenu, { threadMenu = false },
                                newChat = { threadMenu = false; newChat() }) { openAction(current, it) }
                        }
                    },
                )
            }) { padding ->
                val content = Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding)
                when {
                    !connected -> Setup(state, model::connect, content)
                    selected == null -> key(state.newDraft) {
                        Column(content) {
                            Box(Modifier.weight(1f).fillMaxWidth().padding(24.dp), contentAlignment = Alignment.Center) {
                                Text("New conversation", style = MaterialTheme.typography.headlineSmall)
                            }
                            Composer(state.newDraft, state, model, Modifier.align(Alignment.CenterHorizontally), newChat = true)
                        }
                    }
                    else -> key(selected.id) {
                        val bottomAndSides = PaddingValues(start = padding.calculateStartPadding(LocalLayoutDirection.current),
                            end = padding.calculateEndPadding(LocalLayoutDirection.current), bottom = padding.calculateBottomPadding())
                        Detail(state, model, Modifier.fillMaxSize().padding(bottomAndSides).consumeWindowInsets(padding),
                            headerHeight = padding.calculateTopPadding())
                    }
                }
            }
        }
        if (!connected) chat()
        else if (wide) Row(Modifier.fillMaxSize()) {
            Surface(Modifier.width(304.dp).fillMaxHeight(), color = MaterialTheme.colorScheme.surfaceContainerLow) {
                Threads(state, model::select, model::refreshThreads, { settings = true }, newChat, openAction,
                    Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing))
            }
            Box(Modifier.weight(1f)) { chat() }
        } else ModalNavigationDrawer(drawerState = drawer, drawerContent = {
            ModalDrawerSheet(drawer, Modifier.widthIn(max = 336.dp).fillMaxWidth(.88f),
                drawerContainerColor = MaterialTheme.colorScheme.surfaceContainerLow) {
                Threads(state, { row ->
                    keyboard?.hide()
                    model.select(row)
                    scope.launch { drawer.close() }
                }, model::refreshThreads, { settings = true }, newChat, openAction, Modifier.fillMaxSize(),
                    close = { keyboard?.hide(); scope.launch { drawer.close() } },
                    searchAvailable = drawer.currentValue == DrawerValue.Open && drawer.targetValue == DrawerValue.Open)
            }
        }, content = chat)
    }
    conversationAction?.let { (row, action) ->
        key(row.id, action) { ConversationActionDialog(row, action, model) { conversationAction = null } }
    }
    if (settings) {
        ServerDetails(state.host.orEmpty(), model, state.notificationsEnabled, state.pushStatus, dismiss = { settings = false }, forget = {
            settings = false
            model.disconnect()
        })
    }
}

@Composable
private fun Setup(state: HeyState, connect: (String, String, String, String) -> Unit, modifier: Modifier) {
    var host by rememberSaveable { mutableStateOf("") }
    var token by remember { mutableStateOf("") }
    var showAccess by rememberSaveable { mutableStateOf(false) }
    var clientId by remember { mutableStateOf("") }
    var clientSecret by remember { mutableStateOf("") }
    Box(modifier, contentAlignment = Alignment.TopCenter) {
        Column(Modifier.widthIn(max = 480.dp).verticalScroll(rememberScrollState()).padding(24.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp)) {
            Text("Connect to hey", style = MaterialTheme.typography.headlineMedium)
            OutlinedTextField(host, { host = it }, Modifier.fillMaxWidth(), label = { Text("Server URL") },
                singleLine = true, keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri))
            OutlinedTextField(token, { token = it }, Modifier.fillMaxWidth(), label = { Text("Token") },
                singleLine = true, visualTransformation = PasswordVisualTransformation(),
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password))
            TextButton(onClick = { showAccess = !showAccess }) {
                Text(if (showAccess) "Hide Cloudflare Access" else "Cloudflare Access (optional)")
            }
            if (showAccess) {
                OutlinedTextField(clientId, { clientId = it }, Modifier.fillMaxWidth(),
                    label = { Text("Client ID") }, singleLine = true,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Ascii, autoCorrectEnabled = false))
                OutlinedTextField(clientSecret, { clientSecret = it }, Modifier.fillMaxWidth(),
                    label = { Text("Client secret") }, singleLine = true,
                    visualTransformation = PasswordVisualTransformation(),
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password))
            }
            state.setupError?.let { Text(it, color = MaterialTheme.colorScheme.error) }
            Button(onClick = { connect(host, token, clientId, clientSecret) }, enabled = !state.loadingConnection &&
                host.isNotBlank() && token.isNotBlank()) { Text("Connect") }
        }
    }
}

@Composable
private fun Threads(
    state: HeyState, select: (ThreadSummary) -> Unit, refresh: () -> Unit, settings: () -> Unit,
    newChat: () -> Unit, openAction: (ThreadSummary, ConversationAction) -> Unit,
    modifier: Modifier, close: (() -> Unit)? = null, searchAvailable: Boolean = true,
) {
    var search by rememberSaveable { mutableStateOf("") }
    var editingSearch by remember(searchAvailable) { mutableStateOf(false) }
    val searchFocus = remember { FocusRequester() }
    val keyboard = LocalSoftwareKeyboardController.current
    LaunchedEffect(editingSearch) {
        if (editingSearch) {
            searchFocus.requestFocus()
            keyboard?.show()
        }
    }
    val listError = afterReconnectGrace(state.listError, state.resumeEpoch)
    var archived by rememberSaveable { mutableStateOf(false) }
    val rows = state.threads.orEmpty().map { row ->
        row.copy(archived = state.activities[row.id]?.archived ?: row.archived)
    }.filter { row ->
        row.archived == archived && (row.title.contains(search, ignoreCase = true) ||
            row.id.contains(search, ignoreCase = true) || row.project?.contains(search, ignoreCase = true) == true)
    }.sortedByDescending { it.pinned }
    val colors = MaterialTheme.colorScheme
    Column(modifier.padding(top = 8.dp)) {
        Row(Modifier.fillMaxWidth().padding(start = 20.dp, end = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(if (archived) "Archived" else "Conversations", Modifier.weight(1f),
                style = MaterialTheme.typography.titleLarge)
            if (archived) TextButton(onClick = { archived = false }) { Text("Show all") }
            else IconButton(onClick = { archived = true }) { ChatIcon(ChatGlyph.Archive, "Archived conversations") }
            if (close != null) IconButton(onClick = close) { ChatIcon(ChatGlyph.Close, "Close conversations") }
        }
        if (editingSearch) TextField(search, { search = it }, Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 8.dp)
            .focusRequester(searchFocus),
            placeholder = { Text("Search conversations") }, singleLine = true, shape = MaterialTheme.shapes.extraLarge,
            leadingIcon = { ChatIcon(ChatGlyph.Search) },
            trailingIcon = if (search.isEmpty()) null else ({
                IconButton(onClick = { search = "" }) { ChatIcon(ChatGlyph.Close, "Clear search") }
            }), colors = TextFieldDefaults.colors(focusedContainerColor = colors.surfaceContainerHigh,
                unfocusedContainerColor = colors.surfaceContainer, focusedIndicatorColor = Color.Transparent,
                unfocusedIndicatorColor = Color.Transparent))
        listError?.let { ConnectionError(it, refresh) }
        if (state.threads == null && listError == null) LoadingIndicator(Modifier.padding(16.dp))
        if (state.threads != null && rows.isEmpty()) Text(if (search.isNotBlank()) "No matches." else if (archived) "Nothing archived." else "No conversations yet.",
            Modifier.padding(20.dp), color = colors.onSurfaceVariant)
        var actionHeightPx by remember { mutableStateOf(0) }
        val actionClearance = 12.dp + with(LocalDensity.current) { actionHeightPx.toDp() }
        Box(Modifier.weight(1f).fillMaxWidth()) {
            LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(
                start = 8.dp, end = 8.dp, top = 4.dp, bottom = actionClearance,
            )) {
                items(rows, key = { it.id }) { row ->
                    ConversationRow(row, state.activities[row.id]?.status ?: row.status, state.selected?.id == row.id,
                        select = { select(row) }, openAction = { openAction(row, it) })
                }
            }
            // No toolbar background: rows scroll behind these two independent groups.
            Row(Modifier.align(Alignment.BottomCenter).fillMaxWidth().onSizeChanged { actionHeightPx = it.height }
                .padding(start = 12.dp, end = 12.dp, bottom = 8.dp),
                horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                Button(onClick = newChat, elevation = ButtonDefaults.buttonElevation(defaultElevation = 2.dp)) {
                    ChatIcon(ChatGlyph.NewChat)
                    Text("New", Modifier.padding(start = 8.dp))
                }
                Surface(shape = CircleShape, color = colors.surfaceContainerHighest, shadowElevation = 2.dp) {
                    Row {
                        IconButton(onClick = { editingSearch = true }, enabled = searchAvailable) {
                            ChatIcon(ChatGlyph.Search, "Search conversations")
                        }
                        IconButton(onClick = settings) { ChatIcon(ChatGlyph.Settings, "Server settings") }
                    }
                }
            }
        }
    }
}

@Composable
private fun ConversationRow(row: ThreadSummary, status: String, active: Boolean,
    select: () -> Unit, openAction: (ConversationAction) -> Unit) {
    val colors = MaterialTheme.colorScheme
    var contextMenu by remember { mutableStateOf(false) }
    Box {
        Surface(shape = MaterialTheme.shapes.large,
            color = if (active) colors.secondaryContainer else Color.Transparent,
            contentColor = if (active) colors.onSecondaryContainer else colors.onSurface,
            modifier = Modifier.fillMaxWidth().semantics { selected = active }) {
            Row(Modifier.heightIn(min = 48.dp).combinedClickable(onClick = select,
                onLongClickLabel = "Conversation actions", onLongClick = { contextMenu = true })
                .padding(horizontal = 12.dp, vertical = 8.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                if (row.pinned) ChatIcon(ChatGlyph.Pin, "Pinned")
                Column(Modifier.weight(1f)) {
                    Text(row.title, maxLines = 2, overflow = TextOverflow.Ellipsis,
                        style = if (active) MaterialTheme.typography.titleSmall else MaterialTheme.typography.bodyMedium)
                    row.project?.let { Text(it, maxLines = 1, overflow = TextOverflow.Ellipsis,
                        style = MaterialTheme.typography.labelSmall, color = colors.onSurfaceVariant) }
                }
                ThreadStatusIcon(status)
            }
        }
        ConversationMenu(row, contextMenu, { contextMenu = false }, select = openAction)
    }
}

@Composable
private fun Detail(state: HeyState, model: HeyModel, modifier: Modifier, headerHeight: Dp) {
    val selected = state.selected ?: return
    val thread = selected.id
    val transcript = state.transcript
    val live = transcript?.live
    val liveAttachments = state.liveAttachments?.takeIf { it.thread == thread && it.run == live?.id }?.items.orEmpty()
    val showLivePrompt = !live?.prompt.isNullOrBlank() || liveAttachments.isNotEmpty()
    val threadError = afterReconnectGrace(state.threadError, state.resumeEpoch)
    val notFollowing = afterReconnectGrace(
        if (live?.id != null && !state.following) "Connecting to run…" else null, state.resumeEpoch,
    )
    var reviewing by remember(live?.id) { mutableStateOf<Long?>(null) }
    val approval = live?.approvals?.get(reviewing)
    val scroll = rememberLazyListState()
    val scope = rememberCoroutineScope()
    val threshold = with(LocalDensity.current) { 56.dp.roundToPx() }
    val awayFromLatest by remember(scroll, threshold) {
        derivedStateOf { scroll.firstVisibleItemIndex > 0 || scroll.firstVisibleItemScrollOffset > threshold }
    }
    LaunchedEffect(state.sentRevision) { scroll.requestScrollToItem(0) }
    // Capture the anchor before Compose lays out the new saved rows in place of the live tail.
    val followOnSave = remember(state.latestRevision) { !awayFromLatest }
    LaunchedEffect(state.latestRevision) { if (followOnSave) scroll.requestScrollToItem(0) }
    val historyCursor = state.historyWindow?.start ?: 0
    val hasOlder = historyCursor > 0
    // Count the rows ahead of the history marker, including the live tail.
    val olderBoundary = (transcript?.history?.size ?: 0) +
        (if (transcript?.ending != null) 1 else 0) +
        (if (live != null) 1 else 0) + (if (showLivePrompt) 1 else 0)
    LaunchedEffect(thread, historyCursor, olderBoundary, state.loadingOlder, state.olderError, state.resumeEpoch) {
        if (hasOlder && !state.loadingOlder && state.olderError == null) {
            snapshotFlow {
                val layout = scroll.layoutInfo
                // Wait for layout to catch up with the current page before deciding again.
                layout.totalItemsCount == olderBoundary + 1 &&
                    nearOlderHistory(layout.visibleItemsInfo.maxOfOrNull { it.index }, olderBoundary)
            }.first { it }
            model.loadOlder(thread)
        }
    }
    val notices: @Composable () -> Unit = {
        threadError?.let { ConnectionError(it) { model.followSelected() } }
        state.approvalMessage?.let { Text(it, Modifier.padding(16.dp)) }
        if (live != null && !live.ended && live.approvals.isNotEmpty()) {
            val available = live.approvals.values.firstOrNull { it.id !in state.submitted }
            val isPlan = available?.ask?.text("kind") == "plan"
            Surface(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp),
                shape = MaterialTheme.shapes.large, color = MaterialTheme.colorScheme.tertiaryContainer) {
                Row(Modifier.padding(horizontal = 12.dp, vertical = 8.dp), verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(if (available == null) "Decision sent" else if (isPlan) "Plan ready" else "Waiting for you",
                        Modifier.weight(1f), style = MaterialTheme.typography.titleSmall)
                    Button(enabled = state.following && available != null,
                        onClick = { reviewing = available?.id }) { Text("Review") }
                }
            }
        }
    }
    Column(modifier) {
        Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.TopCenter) {
            if (transcript == null) {
                if (threadError == null) LoadingIndicator(Modifier.padding(top = headerHeight + 24.dp))
            } else {
                LazyColumn(Modifier.widthIn(max = 760.dp).fillMaxSize(), reverseLayout = true, state = scroll,
                    // Reserve space for the first row at rest, without clipping it during scroll.
                    contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = headerHeight + 12.dp, bottom = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    transcript.ending?.let { ending -> item("ending") { Text(ending) } }
                    if (live != null) {
                        item("live") { key(live.id) { LiveReply(live, notFollowing, live.approvals.isNotEmpty()) } }
                        if (showLivePrompt) item("prompt") {
                            MessageRow(Message("user", live.prompt, attachments = liveAttachments))
                        }
                    }
                    itemsIndexed(transcript.history.asReversed(), key = { index, _ ->
                        transcript.historyKeys[transcript.history.lastIndex - index]
                    }) { _, message -> MessageRow(message) }
                    if (hasOlder) item("older-history") {
                        Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.CenterHorizontally) {
                            if (state.loadingOlder) CircularProgressIndicator(Modifier.size(20.dp)
                                .semantics { contentDescription = "Loading older messages" }, strokeWidth = 2.dp)
                            state.olderError?.let {
                                Text(it, style = MaterialTheme.typography.bodySmall)
                                TextButton(onClick = { model.loadOlder(thread) }) { Text("Retry older messages") }
                            }
                        }
                    }
                    if (!hasOlder && live == null && transcript.history.isEmpty()) {
                        item("empty") { Text("No messages yet.") }
                    }
                }
                if (awayFromLatest) SmallFloatingActionButton(
                    onClick = { scope.launch { scroll.animateScrollToItem(0) } },
                    modifier = Modifier.align(Alignment.BottomCenter).padding(bottom = 8.dp).size(48.dp),
                    shape = androidx.compose.foundation.shape.CircleShape,
                    containerColor = MaterialTheme.colorScheme.surfaceContainerHigh,
                    contentColor = MaterialTheme.colorScheme.onSurface,
                ) { ChatIcon(ChatGlyph.Latest, "Jump to latest message") }
            }
        }
        notices()
        Composer(thread, state, model, Modifier.align(Alignment.CenterHorizontally))
    }
    if (approval != null && live.id != null && state.following && approval.id !in state.submitted) {
        val submit: (kotlinx.serialization.json.JsonElement) -> Unit = { decision ->
            reviewing = null
            model.answer(live.id, approval.id, decision)
        }
        if (approval.ask.text("kind") == "plan") PlanReview(approval, dismiss = { reviewing = null }, submit = submit)
        else ApprovalDialog(approval, dismiss = { reviewing = null }, submit = submit)
    }
}

@Composable
private fun Composer(thread: String, state: HeyState, model: HeyModel, modifier: Modifier, newChat: Boolean = false) {
    val keyboard = LocalSoftwareKeyboardController.current
    val draft = state.drafts[thread].orEmpty()
    val running = state.transcript?.live != null
    val sending = state.sending == thread
    val problem = state.sendProblems[thread]
    val outbox = state.outboxes[thread] ?: Outbox()
    val shared = state.waitingOutbox.takeUnless { newChat }
    val sharedItems = shared?.items.orEmpty()
    val queuePaused = outbox.paused || shared?.paused == true
    val queueReady = state.legacyQueue || shared != null
    val attachments = state.attachments[thread].orEmpty()
    val attaching = thread in state.attaching
    val inputFocus = remember(thread) { FocusRequester() }
    var previousAttachmentCount by remember(thread) { mutableStateOf(attachments.size) }
    LaunchedEffect(attachments.size) {
        val added = attachments.size > previousAttachmentCount
        previousAttachmentCount = attachments.size
        if (added) {
            inputFocus.requestFocus()
            keyboard?.show()
        }
    }
    var viaMention by rememberSaveable(thread) { mutableStateOf(false) }
    var attachmentSources by remember(thread) { mutableStateOf(false) }
    BackHandler(attachmentSources && !attaching && !sending) { attachmentSources = false }
    val context = LocalContext.current
    var capturePath by rememberSaveable(thread) { mutableStateOf<String?>(null) }
    val authority = "${context.packageName}.capture"
    val camera = rememberLauncherForActivityResult(ActivityResultContracts.TakePicture()) { success ->
        val file = capturePath?.let(::File)
        capturePath = null
        if (file != null) {
            if (success) model.attach(thread, listOf(FileProvider.getUriForFile(context, authority, file)), viaMention) { file.delete() }
            else file.delete()
        }
    }
    val filePicker = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) model.attach(thread, listOf(uri), viaMention)
    }
    val photoPicker = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(MAX_ATTACHMENTS)) { uris ->
        if (uris.isNotEmpty()) model.attach(thread, uris, viaMention)
    }
    fun pick(mention: Boolean) {
        viaMention = mention
        attachmentSources = true
    }
    fun launchSource(open: () -> Unit) {
        attachmentSources = false
        keyboard?.hide()
        try { open() } catch (_: ActivityNotFoundException) {
            capturePath?.let { File(it).delete() }
            capturePath = null
            model.attachmentError(thread, "No app is available for that attachment source.")
        } catch (_: IOException) {
            model.attachmentError(thread, "Couldn’t prepare a camera photo.")
        }
    }
    val steering = state.steering[thread].orEmpty()
    val planning = state.transcript?.planning == true
    val slash = slashInput(draft)
    val suggestions = if (newChat) emptyList() else commandSuggestions(draft)
    val action = composerAction(draft, running)
    val colors = MaterialTheme.colorScheme
    var field by remember(thread) { mutableStateOf(TextFieldValue(draft, TextRange(draft.length))) }
    val fieldValue = if (field.text == draft) field else TextFieldValue(draft, TextRange(draft.length))
    var sendDialog by remember(thread, running) { mutableStateOf(false) }
    val canControl = state.following && state.sending == null && queueReady
    val editor: @Composable () -> Unit = {
        Column(Modifier.fillMaxWidth().padding(start = 12.dp, end = 6.dp, top = 4.dp, bottom = 4.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp)) {
            if (state.changingPlan == thread) Text("Updating plan mode…", style = MaterialTheme.typography.bodySmall)
            if (newChat && slash != null) Text("Commands work once a conversation starts. Use // for a literal slash.",
                style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
            if (suggestions.isNotEmpty()) SlashSuggestions(suggestions) { command ->
                val selected = "/${command.keyword} "
                field = TextFieldValue(selected, TextRange(selected.length))
                model.editDraft(thread, selected)
            }
            state.commandFeedback?.takeIf(String::isNotBlank)?.let {
                Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            if (!newChat) state.queueProblem?.let {
                Text(it, style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
            }
            if (sharedItems.isNotEmpty() || shared?.paused == true || outbox.items.isNotEmpty() || steering.isNotEmpty()) {
                var showOutbox by rememberSaveable(thread) { mutableStateOf(false) }
                val count = outbox.items.size + sharedItems.count { !it.steering }
                val steers = steering.size + sharedItems.count { it.steering }
                val label = listOfNotNull(
                    "$count queued".takeIf { count > 0 },
                    "$steers steering".takeIf { steers > 0 },
                    "Paused".takeIf { queuePaused },
                ).joinToString(" · ")
                Row(verticalAlignment = Alignment.CenterVertically) {
                    TextButton(onClick = { showOutbox = !showOutbox }, modifier = Modifier.weight(1f, fill = false)) {
                        Text(if (showOutbox) "$label  ▴" else "$label  ▾")
                    }
                    if (queuePaused) TextButton(enabled = state.sending == null && problem == null,
                        onClick = { model.resumeQueue(thread) }) { Text("Resume") }
                }
                if (!showOutbox) sharedItems.firstOrNull()?.let { item ->
                    Text(item.prompt, Modifier.padding(horizontal = 12.dp), maxLines = 1,
                        overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
                }
                if (showOutbox) Column(Modifier.fillMaxWidth().heightIn(max = 160.dp).verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    sharedItems.forEach { item -> key(item.id) {
                        val kind = if (item.steering) "Steering" else "Queued"
                        val status = when (item.state) {
                            "claimed" -> " · sending"
                            "needs_review" -> " · delivery unconfirmed"
                            else -> ""
                        }
                        PendingMessage(kind + status, item.prompt,
                            remove = if (item.removable) ({ model.removeSharedQueueItem(thread, item.id) }) else null,
                            removeEnabled = state.sending == null)
                    } }
                    val canEdit = draft.isBlank() && attachments.isEmpty() && !attaching && state.sending == null
                    for (message in steering) key(message) {
                        PendingMessage("Steering", message.text,
                            editEnabled = canEdit && state.following && steering.first { it.text == message.text } == message,
                            edit = { model.editSteering(thread, message) })
                    }
                    outbox.items.forEachIndexed { index, reply -> key(reply.id) {
                        val names = reply.attachments.joinToString(", ") { it.name }
                        PendingMessage("Queued", if (names.isEmpty()) reply.text else "${reply.text}\n$names",
                            editEnabled = canEdit, edit = { model.editQueued(thread, reply.id) },
                            remove = { model.removeQueued(thread, reply.id) })
                    } }
                }
            }
            if (attachments.isNotEmpty()) AttachmentPreviews(attachments, !sending) { model.removeAttachment(thread, it) }
            state.attachmentErrors[thread]?.let { Text(it, color = colors.error, style = MaterialTheme.typography.bodySmall) }
            if (attachmentTrigger(draft) && !attaching && !sending && attachments.size < MAX_ATTACHMENTS) {
                TextButton(onClick = { pick(true) }) { Text("Attach a file or photo") }
            }
            state.planError?.let { Text(it, color = MaterialTheme.colorScheme.error,
                style = MaterialTheme.typography.bodySmall) }
            if (problem != null) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(problem, Modifier.weight(1f), color = MaterialTheme.colorScheme.error,
                        style = MaterialTheme.typography.bodySmall)
                    if (newChat && state.unconfirmedFirstSend) {
                        TextButton(onClick = { model.checkFirstSend(thread) }, enabled = state.sending == null) { Text("Check delivery") }
                    } else TextButton(onClick = { model.acknowledgeSendProblem(thread) }) { Text("Dismiss") }
                }
            }
            Row(horizontalArrangement = Arrangement.spacedBy(2.dp), verticalAlignment = Alignment.Bottom) {
                IconButton(onClick = { if (attachmentSources) attachmentSources = false else pick(attachmentTrigger(draft)) },
                    enabled = !attaching && !sending && attachments.size < MAX_ATTACHMENTS,
                    colors = IconButtonDefaults.iconButtonColors(containerColor = if (attachmentSources)
                        colors.surfaceContainerHigh else Color.Transparent)) {
                    if (attaching) CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                    else if (attachmentSources) ChatIcon(ChatGlyph.Close, "Close attachments")
                    else ChatIcon(ChatGlyph.Add, "Add attachment")
                }
                val hint = when {
                    newChat -> "Message hey"
                    planning -> "Describe what to plan"
                    else -> "Reply"
                }
                BasicTextField(fieldValue, {
                    field = it
                    if (it.text != draft) model.editDraft(thread, it.text)
                }, Modifier.weight(1f).focusRequester(inputFocus).semantics { contentDescription = hint }, readOnly = sending,
                    textStyle = MaterialTheme.typography.bodyLarge.copy(color = colors.onSurface),
                    cursorBrush = SolidColor(colors.primary), maxLines = 5, decorationBox = { input ->
                        Box(Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(horizontal = 6.dp, vertical = 12.dp),
                            contentAlignment = Alignment.CenterStart) {
                            if (draft.isEmpty()) Text(hint, color = colors.onSurfaceVariant, style = MaterialTheme.typography.bodyLarge)
                            input()
                        }
                    })
                val enabled = (newChat || state.transcript != null) && state.sending == null && state.changingPlan == null && when (action) {
                    ComposerAction.Stop -> canControl
                    ComposerAction.Run -> !newChat && !slash?.name.isNullOrEmpty()
                    ComposerAction.Send -> !attaching && draft.isNotBlank() && (running ||
                        (state.planError == null && problem == null && state.threadError == null))
                }
                FilledIconButton(enabled = enabled, onClick = {
                    keyboard?.hide()
                    when (action) {
                        ComposerAction.Stop -> model.stop(thread)
                        ComposerAction.Run -> model.executeSlash(thread)
                        ComposerAction.Send -> if (running) sendDialog = true else model.send(thread)
                    }
                }) {
                    if (sending) CircularProgressIndicator(Modifier.size(18.dp).semantics { contentDescription = "Working" },
                        color = colors.onSurfaceVariant, strokeWidth = 2.dp)
                    else when (action) {
                        ComposerAction.Stop -> ChatIcon(ChatGlyph.Stop, "Stop reply")
                        ComposerAction.Run -> ChatIcon(ChatGlyph.Run, "Run command")
                        ComposerAction.Send -> ChatIcon(ChatGlyph.Send, "Send")
                    }
                }
            }
            if (sendDialog && running) SendReplyDialog(
                canQueue = state.sending == null && !attaching && queueReady,
                canSteer = canControl && problem == null && attachments.isEmpty() && !attaching,
                canInterrupt = canControl && problem == null && !attaching &&
                    sharedItems.isEmpty() && shared?.paused != true,
                canStop = canControl, stop = { model.stop(thread) },
                dismiss = { sendDialog = false },
                queue = { model.queue(thread) }, steer = { model.steer(thread) },
                interrupt = { model.stop(thread, sendDraft = true) },
            )
        }
    }
    Box(modifier.widthIn(max = 760.dp).fillMaxWidth().padding(horizontal = 12.dp, vertical = 4.dp)) {
        Surface(color = if (planning) colors.secondaryContainer else colors.surfaceContainerLow,
            shape = MaterialTheme.shapes.extraLarge, content = editor)
        AttachmentSourceMenu(attachmentSources && !attaching && !sending, dismiss = { attachmentSources = false },
            camera = { launchSource {
                val cache = File(context.cacheDir, "attachment-captures").apply { mkdirs() }
                val file = File.createTempFile("Photo-", ".jpg", cache)
                capturePath = file.path
                camera.launch(FileProvider.getUriForFile(context, authority, file))
            } },
            photos = { launchSource { photoPicker.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly)) } },
            files = { launchSource { filePicker.launch(arrayOf("*/*")) } },
        )
    }
}

@Composable
private fun SendReplyDialog(
    canQueue: Boolean, canSteer: Boolean, canInterrupt: Boolean, canStop: Boolean,
    dismiss: () -> Unit, queue: () -> Unit, steer: () -> Unit, interrupt: () -> Unit, stop: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text("Send while hey is replying?") },
        text = {
            Column {
                TextButton(onClick = { dismiss(); queue() }, enabled = canQueue) { Text("Queue for after this reply") }
                TextButton(onClick = { dismiss(); steer() }, enabled = canSteer) { Text("Steer this reply") }
                TextButton(onClick = { dismiss(); interrupt() }, enabled = canInterrupt) { Text("Stop and send now") }
                TextButton(onClick = { dismiss(); stop() }, enabled = canStop) { Text("Stop and keep draft") }
            }
        },
        confirmButton = { TextButton(onClick = dismiss) { Text("Cancel") } },
    )
}

@Composable
internal fun MessageRow(message: Message, rich: Boolean = true) {
    if (message.role == "summary") {
        CompactionSummary(message.text)
        return
    }
    val user = message.role == "user"
    val colors = MaterialTheme.colorScheme
    if (user) {
        BoxWithConstraints(Modifier.fillMaxWidth(), contentAlignment = Alignment.CenterEnd) {
            val bubbleWidth = maxWidth * .88f
            val mediaWidth = minOf(maxWidth * .75f, 280.dp)
            Column(horizontalAlignment = Alignment.End, verticalArrangement = Arrangement.spacedBy(4.dp),
                modifier = Modifier.semantics { contentDescription = "You" }) {
                if (message.attachments.isNotEmpty()) SentAttachments(message.attachments, Modifier.width(mediaWidth))
                if (message.text.isNotBlank()) Surface(color = colors.secondaryContainer, contentColor = colors.onSecondaryContainer,
                    shape = MaterialTheme.shapes.extraLarge, modifier = Modifier.widthIn(max = bubbleWidth)) {
                    SelectionContainer(Modifier.padding(horizontal = 16.dp, vertical = 10.dp)) {
                        Text(message.text, style = MaterialTheme.typography.bodyLarge)
                    }
                }
            }
        }
    } else Column(Modifier.fillMaxWidth().padding(horizontal = 4.dp, vertical = 4.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp)) {
        if (message.parts.isNotEmpty()) ReplyTimeline(message.parts, rich)
        else if (message.text.isNotBlank()) {
            if (rich) ResponseMarkdown(message.text)
            else SelectionContainer { Text(message.text, style = MaterialTheme.typography.bodyLarge) }
        }
    }
}

@Composable
private fun LiveReply(run: Run, reconnecting: String?, waitingForInput: Boolean) {
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        val sections = run.parts.displaySections()
        if (sections.isNotEmpty()) {
            MessageRow(Message("assistant", "", sections), rich = run.ended)
        }
        val status = reconnecting ?: run.status
        if (!run.ended && status != null && (!waitingForInput || reconnecting != null)) {
            Row(Modifier.padding(horizontal = 4.dp, vertical = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp)
                Text(status, style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
    }
}

// Don't flash an offline banner while the VPN and streams wake back up.
@Composable
private fun afterReconnectGrace(status: String?, resumeEpoch: Long): String? {
    var visible by remember(status, resumeEpoch) { mutableStateOf(false) }
    LaunchedEffect(status, resumeEpoch) {
        if (status != null) {
            delay(1_000L)
            visible = true
        }
    }
    return status.takeIf { visible }
}

@Composable
private fun ConnectionError(message: String, retry: () -> Unit) {
    Row(Modifier.fillMaxWidth().padding(horizontal = 8.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(message, Modifier.weight(1f), color = MaterialTheme.colorScheme.error)
        TextButton(onClick = retry) { Text("Retry") }
    }
}

@Composable
private fun ApprovalDialog(approval: Approval, dismiss: () -> Unit, submit: (kotlinx.serialization.json.JsonElement) -> Unit) {
    val ask = approval.ask
    val kind = ask.text("kind")
    val question = kind == "question"
    // A tool ask only names the tool; its exact arguments are not bound to the ask.
    val canApprove = kind in setOf("directory", "question")
    var reply by remember(approval.id) { mutableStateOf("") }
    val answer = { text: String -> submit(JsonObject(mapOf("answer" to JsonPrimitive(text)))) }
    val message = when (kind) {
        "tool" -> listOfNotNull(ask.text("name"), ask.text("agent")?.let { "Requested by $it" },
            ask.text("machine")?.let { "Runs on $it" },
            "Review and allow this call in the terminal.").joinToString("\n\n")
        "directory" -> "${ask.text("path")} on ${ask.text("machine")}"
        "question" -> ask.text("question").orEmpty()
        else -> "Answer this request in the terminal."
    }
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text(when (kind) {
            "question" -> "Question"
            "directory" -> "Allow directory access?"
            "tool" -> "Allow tool call?"
            else -> "Request"
        }) },
        text = {
            Column(Modifier.heightIn(max = 400.dp).verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(8.dp)) {
                SelectionContainer { Text(message) }
                if (question) {
                    ask["choices"].array().mapNotNull { it.text() }.forEach { choice ->
                        FilledTonalButton(onClick = { answer(choice) }, modifier = Modifier.fillMaxWidth()) { Text(choice) }
                    }
                    OutlinedTextField(reply, { reply = it }, label = { Text("Your reply") })
                }
            }
        },
        confirmButton = {
            if (canApprove) TextButton(enabled = !question || reply.isNotBlank(), onClick = {
                if (question) answer(reply.trim()) else submit(JsonPrimitive("once"))
            }) { Text(if (question) "Send reply" else "Allow once") }
        },
        dismissButton = {
            Row {
                TextButton(onClick = dismiss) { Text("Close") }
                if (kind == "tool" || kind == "directory") {
                    TextButton(onClick = { submit(JsonPrimitive("decline")) }) { Text("Deny") }
                }
            }
        },
    )
}
