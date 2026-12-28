part of '../air_tasks_view.dart';

/// 分页的任务卡：表头被钉住，主体至少铺满一屏。
///
/// 和 Web 是同一套形状（`.directory-task-panel.is-paged` + `position: sticky`）：
/// 只有一个滚动口（外层 CustomScrollView），表头的包含块是这一组 sliver
/// （[SliverMainAxisGroup]）—— 所以面板走完它自己撒手，不需要谁去「接力」，
/// 也不存在「现在该谁滚」这份状态。
///
/// 表头高度必须是个确定值（[SliverPersistentHeaderDelegate] 的要求），而抬头 +
/// 筛选是两行会随字体缩放长高的真实控件，估一个数迟早在大字号下溢出。所以这里
/// **量**：先按未钉住的普通 sliver 摆一帧（同一棵树里的探针把那帧的高度读出来），
/// 拿到确切高度之后再换成钉住的 [SliverPersistentHeader]。换字体大小（
/// didChangeDependencies 里的 textScaler）和换宽度都会让量测作废重来。
class _PinnedTaskPanelSliver extends StatefulWidget {
  const _PinnedTaskPanelSliver({
    required this.head,
    required this.headKey,
    required this.bodyBuilder,
  });

  /// 表头（抬头 + 筛选，一个整体）。
  final Widget head;

  /// 宿主换页后用它把表头带回视野。
  final GlobalKey headKey;

  /// 主体。参数是算出来的 `minHeight`（一个滚动口高 − 表头高；表头还没量出来时
  /// 为 null）。
  final Widget Function(double? minHeight) bodyBuilder;

  @override
  State<_PinnedTaskPanelSliver> createState() => _PinnedTaskPanelSliverState();
}

class _PinnedTaskPanelSliverState extends State<_PinnedTaskPanelSliver> {
  /// 表头的自然高度；null = 还没量出来。
  double? _extent;

  /// 上一次量测所用的宽度。换宽度（旋转、分屏）要按新宽度重量一遍。
  double? _probedWidth;

  final _probeKey = GlobalKey();

  TextScaler? _scaler;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final scaler = MediaQuery.textScalerOf(context);
    if (_scaler != scaler) {
      _scaler = scaler;
      // 重建中写字段是安全的；表头高度会随字号变，旧的那个数必须作废。
      _extent = null;
    }
  }

  void _scheduleMeasure(double width) {
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      if (_probedWidth != width) {
        setState(() {
          _probedWidth = width;
          _extent = null;
        });
        return;
      }
      final box = _probeKey.currentContext?.findRenderObject() as RenderBox?;
      if (box == null || !box.hasSize) return;
      final measured = box.size.height;
      if (_extent == null || (measured - _extent!).abs() > 0.5) {
        setState(() => _extent = measured);
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    return SliverLayoutBuilder(
      builder: (context, constraints) {
        final width = constraints.crossAxisExtent;
        _probedWidth ??= width;
        if (_probedWidth != width || _extent == null) _scheduleMeasure(width);
        final extent = _extent;
        final viewport = constraints.viewportMainAxisExtent;
        return SliverMainAxisGroup(
          slivers: [
            if (extent == null)
              // 量测帧：同一个表头先当普通 sliver 摆着（这一帧不钉住，肉眼看不出
              // 差别 —— 页面刚建出来还没人滚），探针把它的高度读走。
              SliverToBoxAdapter(
                child: SizedBox(
                  key: _probeKey,
                  width: width,
                  child: _PinnedCardTop(child: widget.head),
                ),
              )
            else
              SliverPersistentHeader(
                pinned: true,
                delegate: _TaskPanelHeadDelegate(
                  extent: extent,
                  child: KeyedSubtree(
                    key: widget.headKey,
                    child: _PinnedCardTop(child: widget.head),
                  ),
                ),
              ),
            SliverToBoxAdapter(
              child: _PinnedCardBottom(
                child: widget.bodyBuilder(
                  extent == null || viewport <= extent
                      ? null
                      : viewport - extent,
                ),
              ),
            ),
          ],
        );
      },
    );
  }
}

/// 钉住那段滚动时卡片被拆成两半：表头那半领上边框 + 上圆角，主体那半领下边框 +
/// 下圆角。表头那半必须自带**不透明**底色 —— 行会从它下面穿过去，而它已经不在
/// 卡片的裁剪范围里了。
class _PinnedCardTop extends StatelessWidget {
  const _PinnedCardTop({required this.child});

  final Widget child;

  @override
  Widget build(BuildContext context) {
    // 用 Container 而不是 DecoratedBox：`Container` 会把边框那 1px 让给内边距，
    // 孩子不会被画在边框底下（和上面那张整卡的做法一致）。
    return Container(
      decoration: const BoxDecoration(
        color: AppColors.panel,
        borderRadius: AirDirectoryTaskPanel.topRadius,
        border: Border(
          top: BorderSide(color: AppColors.line),
          left: BorderSide(color: AppColors.line),
          right: BorderSide(color: AppColors.line),
        ),
      ),
      clipBehavior: Clip.antiAlias,
      child: child,
    );
  }
}

/// 主体那半：下边框 + 下圆角（同 Web 给 `#directory-task-list` / 分页条补的那两个
/// 圆角）。
class _PinnedCardBottom extends StatelessWidget {
  const _PinnedCardBottom({required this.child});

  final Widget child;

  @override
  Widget build(BuildContext context) {
    return Container(
      decoration: const BoxDecoration(
        color: AppColors.panel,
        borderRadius: AirDirectoryTaskPanel.bottomRadius,
        border: Border(
          bottom: BorderSide(color: AppColors.line),
          left: BorderSide(color: AppColors.line),
          right: BorderSide(color: AppColors.line),
        ),
      ),
      clipBehavior: Clip.antiAlias,
      child: child,
    );
  }
}

/// 高度量出来之后交给它的钉住表头。
class _TaskPanelHeadDelegate extends SliverPersistentHeaderDelegate {
  _TaskPanelHeadDelegate({required this.extent, required this.child});

  final double extent;
  final Widget child;

  @override
  double get minExtent => extent;

  @override
  double get maxExtent => extent;

  @override
  Widget build(
    BuildContext context,
    double shrinkOffset,
    bool overlapsContent,
  ) => child;

  @override
  bool shouldRebuild(covariant _TaskPanelHeadDelegate oldDelegate) =>
      oldDelegate.extent != extent || oldDelegate.child != child;
}
